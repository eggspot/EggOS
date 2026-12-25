//! Lets a fragment that was given up know that it is one of those that only help others, for
//! GPUs that only say which were none from the start.

use super::rewrite::{Rewriter, rewrite};
use crate::builder::Builder;
use crate::ir::{
    Alu, Kind, Local, LocalArray, Operation, Results, Shader, SystemValue, Value, Width,
};
use alloc::vec::Vec;

struct Demotions {
    is_given_up: Local,
}

impl Rewriter for Demotions {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        if let Kind::Demote(condition) = kind {
            let zero = builder.integer(0);
            let given_up = match condition {
                Some(condition) => {
                    let before = builder.read_local(self.is_given_up, zero);
                    builder.alu(Alu::Or, &[before, condition])
                }
                None => builder.truth(true),
            };
            builder.write_local(self.is_given_up, zero, given_up);
        }
        Some(kind)
    }

    fn replace(&mut self, builder: &mut Builder, kind: &Kind, _: &[Width]) -> Option<Vec<Value>> {
        if !matches!(kind, Kind::System(SystemValue::HelperInvocation)) {
            return None;
        }
        let zero = builder.integer(0);
        let given_up = builder.read_local(self.is_given_up, zero);
        let was_one = builder.system(SystemValue::HelperInvocation);
        Some(alloc::vec![builder.alu(Alu::Or, &[was_one, given_up])])
    }
}

/// Has the shader itself follow which fragments it gave up, where it asks.
pub(crate) fn follow_demotions(shader: &mut Shader) {
    let (mut asks, mut gives_up) = (false, false);
    shader.body.for_each(&mut |operation| match operation.kind {
        Kind::System(SystemValue::HelperInvocation) => asks = true,
        Kind::Demote(_) => gives_up = true,
        _ => {}
    });
    if !asks || !gives_up {
        return;
    }
    let is_given_up = Local(crate::ir::number(shader.locals.len()));
    shader.locals.push(LocalArray {
        width: Width::Bool,
        length: 1,
    });
    rewrite(shader, &mut Demotions { is_given_up });
    let mut define = |kind: Kind, width: Width| {
        let results: Results = shader.define([width]);
        (results.first, Operation { results, kind })
    };
    let (index, zero) = define(Kind::Constant(0), Width::W32);
    let (value, no) = define(Kind::Constant(0), Width::Bool);
    let write = Operation::effect(Kind::WriteLocal {
        local: is_given_up,
        index,
        value,
    });
    shader.body.operations.splice(0..0, [zero, no, write]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Stage;

    #[test]
    fn a_fragment_that_is_given_up_becomes_a_helper() {
        let mut builder = Builder::new(Shader::new(Stage::Fragment));
        builder.effect(Kind::Demote(None));
        let is_helper = builder.system(SystemValue::HelperInvocation);
        builder.effect(Kind::Demote(Some(is_helper)));
        let mut shader = builder.finish();
        follow_demotions(&mut shader);
        crate::check::check(&shader).unwrap();
        let (mut demotions, mut writes, mut reads) = (0, 0, 0);
        shader.body.for_each(&mut |operation| match operation.kind {
            Kind::Demote(_) => demotions += 1,
            Kind::WriteLocal { .. } => writes += 1,
            Kind::ReadLocal { .. } => reads += 1,
            _ => {}
        });
        assert_eq!((demotions, writes, reads), (2, 3, 2));
    }
}
