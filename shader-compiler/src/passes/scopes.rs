//! Lets a shader written from a graph use a value outside the region that defines it, by
//! carrying it there in a local array: a loop's body defines what the code after the loop uses.
//! [`super::promote_locals`] then makes results of those.

use crate::ir::{Kind, Local, LocalArray, Operation, Region, Results, Shader, Value, Width};
use alloc::vec::Vec;

struct Finder {
    is_visible: Vec<bool>,
    is_escaping: Vec<bool>,
    has_escaped: bool,
}

impl Finder {
    fn region(&mut self, region: &Region) {
        let mut scope: Vec<Value> = Vec::new();
        for operation in &region.operations {
            operation.kind.operands(&mut |&value| {
                if !self.is_visible[value.index()] {
                    self.is_escaping[value.index()] = true;
                    self.has_escaped = true;
                }
            });
            if let Kind::Loop { parameters, .. } = &operation.kind {
                self.show(parameters.iter(), &mut scope);
            }
            for region in operation.kind.regions() {
                self.region(region);
            }
            if let Kind::Loop { parameters, .. } = &operation.kind {
                for value in parameters.iter() {
                    self.is_visible[value.index()] = false;
                }
            }
            self.show(operation.results.iter(), &mut scope);
        }
        for value in scope {
            self.is_visible[value.index()] = false;
        }
    }

    fn show(&mut self, values: impl Iterator<Item = Value>, scope: &mut Vec<Value>) {
        for value in values {
            self.is_visible[value.index()] = true;
            scope.push(value);
        }
    }
}

struct Repair<'a> {
    shader: &'a mut Shader,
    locals: Vec<Option<Local>>,
    is_visible: Vec<bool>,
}

impl Repair<'_> {
    fn define(&mut self, kind: Kind, width: Width, into: &mut Vec<Operation>) -> Value {
        let results = self.shader.define([width]);
        self.locals.push(None);
        self.is_visible.push(true);
        into.push(Operation { results, kind });
        results.first
    }

    fn save(&mut self, results: Results, into: &mut Vec<Operation>) {
        for value in results.iter() {
            if let Some(local) = self.locals[value.index()] {
                let index = self.define(Kind::Constant(0), Width::W32, into);
                into.push(Operation::effect(Kind::WriteLocal {
                    local,
                    index,
                    value,
                }));
            }
        }
    }

    fn region(&mut self, region: &mut Region, parameters: Results) {
        let operations = core::mem::take(&mut region.operations);
        let mut whole = Vec::with_capacity(operations.len());
        self.save(parameters, &mut whole);
        let mut scope: Vec<Value> = parameters.iter().collect();
        for value in parameters.iter() {
            self.is_visible[value.index()] = true;
        }
        for mut operation in operations {
            let mut unseen = Vec::new();
            operation.kind.operands(&mut |&value| {
                if !self.is_visible[value.index()] {
                    unseen.push(value);
                }
            });
            unseen.sort_unstable();
            unseen.dedup();
            let mut replaced = Vec::new();
            for value in unseen {
                let Some(local) = self.locals[value.index()] else {
                    continue;
                };
                let width = self.shader.width(value);
                let index = self.define(Kind::Constant(0), Width::W32, &mut whole);
                let read = self.define(Kind::ReadLocal { local, index }, width, &mut whole);
                replaced.push((value, read));
            }
            operation.kind.operands_mut(&mut |value| {
                if let Some(&(_, read)) = replaced.iter().find(|(old, _)| old == value) {
                    *value = read;
                }
            });
            let around = match &operation.kind {
                Kind::Loop { parameters, .. } => *parameters,
                _ => Results::NONE,
            };
            for inner in operation.kind.regions_mut() {
                self.region(inner, around);
            }
            let results = operation.results;
            whole.push(operation);
            for value in results.iter() {
                self.is_visible[value.index()] = true;
                scope.push(value);
            }
            self.save(results, &mut whole);
        }
        for value in scope {
            self.is_visible[value.index()] = false;
        }
        region.operations = whole;
    }
}

/// Carries every value used outside the region that defines it in a local array.
pub fn repair_scopes(shader: &mut Shader) {
    let count = shader.widths.len();
    let mut finder = Finder {
        is_visible: alloc::vec![false; count],
        is_escaping: alloc::vec![false; count],
        has_escaped: false,
    };
    finder.region(&shader.body);
    if !finder.has_escaped {
        return;
    }
    let locals = finder
        .is_escaping
        .iter()
        .enumerate()
        .map(|(index, &is_escaping)| {
            is_escaping.then(|| {
                let local = Local(crate::ir::number(shader.locals.len()));
                shader.locals.push(LocalArray {
                    width: shader.widths[index],
                    length: 1,
                });
                local
            })
        })
        .collect();
    let mut body = core::mem::take(&mut shader.body);
    let mut repair = Repair {
        shader,
        locals,
        is_visible: alloc::vec![false; count],
    };
    repair.region(&mut body, Results::NONE);
    shader.body = body;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::check::check;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::{Alu, Stage};
    use crate::passes::promote_locals;

    #[test]
    fn a_value_from_a_loop_reaches_the_code_after_it() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let zero = builder.integer(0);
        let limit = read_word(&mut builder, 0);
        let done = builder.begin_block();
        let (again, values) = builder.begin_loop(vec![zero]);
        let square = builder.alu(Alu::IMul, &[values.first, values.first]);
        let goes_on = builder.alu(Alu::ULess, &[square, limit]);
        builder.begin_if(goes_on);
        let next = builder.iadd_constant(values.first, 1);
        builder.branch(again, vec![next]);
        builder.end();
        builder.branch(done, Vec::new());
        builder.end();
        builder.end();
        write_word(&mut builder, 0, square);
        write_word(&mut builder, 1, values.first);
        let mut shader = builder.finish();
        assert!(check(&shader).is_err());
        repair_scopes(&mut shader);
        assert_eq!(check(&shader), Ok(()));
        assert_eq!(compute_words(&shader, &[20], 2), [25, 5]);
        assert!(promote_locals(&mut shader));
        assert_eq!(check(&shader), Ok(()));
        assert_eq!(compute_words(&shader, &[20], 2), [25, 5]);
    }
}
