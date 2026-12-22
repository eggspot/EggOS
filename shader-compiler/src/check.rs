//! Whether a [`Shader`] keeps the form's rules: run in tests after every front end and pass, and
//! by a debug build before a back end.

use crate::ir::{Alu, Kind, Label, Region, Shader, Value, Width};
use alloc::vec::Vec;

/// A rule a shader breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// A region doesn't end with a terminator, or goes on after one.
    Unterminated,
    /// A value is used where it isn't defined.
    OutOfScope(Value),
    /// A value is defined twice.
    DefinedTwice(Value),
    /// A branch names no block or loop around it.
    UnknownLabel(Label),
    /// A terminator carries other values than its target takes.
    WrongValues,
    /// An operation takes or gives a value of a width it can't have.
    WrongWidth(Value),
}

struct Target {
    label: Option<Label>,
    widths: Vec<Width>,
}

struct Checker<'a> {
    shader: &'a Shader,
    is_visible: Vec<bool>,
    is_defined: Vec<bool>,
    labels: Vec<Target>,
}

/// The first rule `shader` breaks.
///
/// # Errors
/// The rule and where.
pub fn check(shader: &Shader) -> Result<(), Fault> {
    let mut checker = Checker {
        shader,
        is_visible: alloc::vec![false; shader.widths.len()],
        is_defined: alloc::vec![false; shader.widths.len()],
        labels: Vec::new(),
    };
    checker.region(&shader.body, &[])
}

impl Checker<'_> {
    fn widths(&self, values: impl Iterator<Item = Value>) -> Vec<Width> {
        values.map(|value| self.shader.width(value)).collect()
    }

    fn define(
        &mut self,
        values: impl Iterator<Item = Value>,
        scope: &mut Vec<Value>,
    ) -> Result<(), Fault> {
        for value in values {
            if core::mem::replace(&mut self.is_defined[value.index()], true) {
                return Err(Fault::DefinedTwice(value));
            }
            self.is_visible[value.index()] = true;
            scope.push(value);
        }
        Ok(())
    }

    fn region(&mut self, region: &Region, yielded: &[Width]) -> Result<(), Fault> {
        let mut scope = Vec::new();
        let count = region.operations.len();
        for (index, operation) in region.operations.iter().enumerate() {
            if operation.kind.is_terminator() != (index + 1 == count) {
                return Err(Fault::Unterminated);
            }
            let mut unseen = None;
            operation.kind.operands(&mut |&value| {
                if !self.is_visible.get(value.index()).is_some_and(|&seen| seen) {
                    unseen = unseen.or(Some(value));
                }
            });
            if let Some(value) = unseen {
                return Err(Fault::OutOfScope(value));
            }
            let results = self.widths(operation.results.iter());
            self.kind(&operation.kind, &results, yielded)?;
            self.define(operation.results.iter(), &mut scope)?;
        }
        for value in scope {
            self.is_visible[value.index()] = false;
        }
        match count {
            0 => Err(Fault::Unterminated),
            _ => Ok(()),
        }
    }

    fn kind(&mut self, kind: &Kind, results: &[Width], yielded: &[Width]) -> Result<(), Fault> {
        match kind {
            Kind::Alu { alu, arguments, .. } => self.alu(*alu, arguments.as_slice(), results),
            Kind::If {
                condition,
                then,
                otherwise,
            } => {
                if self.shader.width(*condition) != Width::Bool {
                    return Err(Fault::WrongWidth(*condition));
                }
                self.region(then, results)?;
                self.region(otherwise, results)
            }
            Kind::Block { label, body } => {
                self.labels.push(Target {
                    label: Some(*label),
                    widths: results.to_vec(),
                });
                let checked = self.region(body, results);
                self.labels.pop();
                checked
            }
            Kind::Loop {
                label,
                initial,
                parameters,
                body,
            } => {
                let widths = self.widths(parameters.iter());
                if self.widths(initial.iter().copied()) != widths {
                    return Err(Fault::WrongValues);
                }
                self.labels.push(Target {
                    label: Some(*label),
                    widths,
                });
                let mut scope = Vec::new();
                self.define(parameters.iter(), &mut scope)?;
                let checked = self.region(body, results);
                self.labels.pop();
                for value in scope {
                    self.is_visible[value.index()] = false;
                }
                checked
            }
            Kind::Yield(values) => match self.widths(values.iter().copied()) == yielded {
                true => Ok(()),
                false => Err(Fault::WrongValues),
            },
            Kind::Branch { label, values } => {
                let target = self
                    .labels
                    .iter()
                    .find(|target| target.label == Some(*label))
                    .ok_or(Fault::UnknownLabel(*label))?;
                match self.widths(values.iter().copied()) == target.widths {
                    true => Ok(()),
                    false => Err(Fault::WrongValues),
                }
            }
            _ => Ok(()),
        }
    }

    fn alu(&self, alu: Alu, arguments: &[Value], results: &[Width]) -> Result<(), Fault> {
        let &[result] = results else {
            return Err(Fault::WrongValues);
        };
        if arguments.len() != alu.arity() {
            return Err(Fault::WrongValues);
        }
        let width = |index: usize| self.shader.width(arguments[index]);
        let same = |index: usize| match width(index) == width(0) {
            true => Ok(()),
            false => Err(Fault::WrongWidth(arguments[index])),
        };
        let gives = |expected: Width| match result == expected {
            true => Ok(()),
            false => Err(Fault::WrongWidth(arguments[0])),
        };
        match alu {
            Alu::Select => {
                if width(0) != Width::Bool || width(1) != width(2) {
                    return Err(Fault::WrongWidth(arguments[0]));
                }
                gives(width(1))
            }
            Alu::FLoadExponent
            | Alu::ShiftLeft
            | Alu::ShiftRight
            | Alu::ShiftRightSigned
            | Alu::ExtractUnsigned
            | Alu::ExtractSigned => gives(width(0)),
            Alu::FExponent
            | Alu::BitCount
            | Alu::FindLowest
            | Alu::FindHighest
            | Alu::FindHighestSigned => gives(Width::W32),
            Alu::Fma => {
                same(1)?;
                same(2)?;
                gives(width(0))
            }
            Alu::Join => {
                same(1)?;
                match result.bits() == 2 * width(0).bits() {
                    true => Ok(()),
                    false => Err(Fault::WrongWidth(arguments[0])),
                }
            }
            Alu::Low | Alu::High => match 2 * result.bits() == width(0).bits() {
                true => Ok(()),
                false => Err(Fault::WrongWidth(arguments[0])),
            },
            Alu::FToF | Alu::FToS | Alu::FToU | Alu::SToF | Alu::UToF | Alu::UToU | Alu::SToS => {
                Ok(())
            }
            _ if alu.is_comparison() => {
                same(1)?;
                gives(Width::Bool)
            }
            _ if alu.arity() == 2 => {
                same(1)?;
                gives(width(0))
            }
            _ => gives(width(0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::ir::{Operation, Results, Stage};

    #[test]
    fn a_value_from_inside_a_region_is_out_of_scope_after_it() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let condition = builder.truth(true);
        builder.begin_if(condition);
        let inside = builder.integer(1);
        builder.end();
        builder.iadd(inside, inside);
        assert_eq!(check(&builder.finish()), Err(Fault::OutOfScope(inside)));
    }

    #[test]
    fn a_region_ends_with_its_only_terminator() {
        let mut shader = Shader::new(Stage::Compute);
        assert_eq!(check(&shader), Err(Fault::Unterminated));
        for _ in 0..2 {
            shader.body.operations.push(Operation::effect(Kind::Return));
        }
        assert_eq!(check(&shader), Err(Fault::Unterminated));
        shader.body.operations.pop();
        assert_eq!(check(&shader), Ok(()));
    }

    #[test]
    fn a_branch_carries_what_its_block_gives() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let label = builder.begin_block();
        builder.branch(label, Vec::new());
        builder.end_with([Width::W32]);
        assert_eq!(check(&builder.finish()), Err(Fault::WrongValues));
    }

    #[test]
    fn widths_of_a_sum_agree() {
        let mut shader = Shader::new(Stage::Compute);
        let values = shader.define([Width::W32, Width::W64, Width::W32]);
        let [a, b, sum] = [0, 1, 2].map(|index| values.get(index).unwrap());
        for value in [a, b] {
            shader.body.operations.push(Operation {
                results: Results {
                    first: value,
                    count: 1,
                },
                kind: Kind::Undefined,
            });
        }
        shader.body.operations.push(Operation {
            results: Results {
                first: sum,
                count: 1,
            },
            kind: Kind::alu(Alu::IAdd, &[a, b]),
        });
        shader.body.operations.push(Operation::effect(Kind::Return));
        assert_eq!(check(&shader), Err(Fault::WrongWidth(b)));
    }
}
