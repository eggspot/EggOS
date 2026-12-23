//! Numbers a workgroup's invocations so that each four the GPU runs next to each other are a
//! square of two by two: what derivatives in a compute shader compare.

use super::rewrite::{Rewriter, rewrite};
use crate::builder::Builder;
use crate::ir::{
    Alu, Kind, Level, Quads, SampleKind, Shader, SubgroupOperation, SystemValue, Value, Width,
};
use alloc::vec::Vec;

struct Orderer {
    across: u32,
    down: u32,
}

fn compares_a_quad(kind: &Kind) -> bool {
    match kind {
        Kind::Derivative(..) => true,
        Kind::Sample(sample) => {
            matches!(sample.level, Level::Implicit | Level::Bias(_))
                && sample.kind != SampleKind::Fetch
        }
        Kind::Subgroup { operation, .. } => matches!(
            operation,
            SubgroupOperation::QuadSwapHorizontal
                | SubgroupOperation::QuadSwapVertical
                | SubgroupOperation::QuadSwapDiagonal
                | SubgroupOperation::QuadRead
        ),
        _ => false,
    }
}

/// Orders the invocations of a compute shader that needs it.
pub fn order_quads(shader: &mut Shader) {
    let [across, down, _] = shader.execution.workgroup;
    let is_square = shader.execution.quads() == Quads::Square && across % 2 == 0 && down % 2 == 0;
    let mut has_quads = false;
    shader
        .body
        .for_each(&mut |operation| has_quads |= compares_a_quad(&operation.kind));
    if is_square && has_quads {
        rewrite(shader, &mut Orderer { across, down });
    }
}

impl Orderer {
    /// The invocation's place, from the numbers the GPU gave out row by row.
    fn place(&self, builder: &mut Builder) -> [Value; 3] {
        let [x, y, z] = [0, 1, 2].map(|axis| builder.system(SystemValue::LocalInvocationId(axis)));
        let rows = builder.imul_constant(y, self.across);
        let number = builder.iadd(rows, x);
        let two = builder.integer(2);
        let one = builder.integer(1);
        let quad = builder.alu(Alu::ShiftRight, &[number, two]);
        let wide = builder.integer(self.across / 2);
        let row = builder.alu(Alu::UDiv, &[quad, wide]);
        let before = builder.imul_constant(row, self.across / 2);
        let column = builder.alu(Alu::ISub, &[quad, before]);
        let place = |builder: &mut Builder, pair: Value, bit: Value| {
            let first = builder.alu(Alu::ShiftLeft, &[pair, one]);
            let bit = builder.alu(Alu::And, &[bit, one]);
            builder.alu(Alu::Or, &[first, bit])
        };
        let x = place(builder, column, number);
        let upper = builder.alu(Alu::ShiftRight, &[number, one]);
        let y = place(builder, row, upper);
        [x, y, z]
    }
}

impl Rewriter for Orderer {
    fn rewrite(&mut self, _: &mut Builder, kind: Kind) -> Option<Kind> {
        Some(kind)
    }

    fn replace(&mut self, builder: &mut Builder, kind: &Kind, _: &[Width]) -> Option<Vec<Value>> {
        match *kind {
            Kind::System(SystemValue::LocalInvocationId(axis @ 0..=1)) => {
                Some(alloc::vec![self.place(builder)[usize::from(axis)]])
            }
            Kind::System(SystemValue::LocalInvocationIndex) => {
                let [x, y, z] = self.place(builder);
                let layers = builder.imul_constant(z, self.across * self.down);
                let rows = builder.imul_constant(y, self.across);
                Some(alloc::vec![builder.sum(&[layers, rows, x])])
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate::{Component, Group, Host, Memory, run};
    use crate::ir::{Derivative, Few, Space, Stage};

    struct Rows {
        across: u32,
        seen: Vec<[u32; 2]>,
    }

    impl Host for Rows {
        fn read(&mut self, _: Memory, _: u64, bytes: &mut [u8]) {
            bytes.fill(0);
        }

        fn write(&mut self, _: Memory, _: u64, bytes: &[u8]) {
            let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            self.seen.push([word(0), word(4)]);
        }

        fn output(&mut self, _: usize, _: Component) -> u64 {
            0
        }

        fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
            let lane = lane as u32;
            u64::from(match value {
                SystemValue::LocalInvocationId(0) => lane % self.across,
                SystemValue::LocalInvocationId(1) => lane / self.across,
                _ => 0,
            })
        }
    }

    #[test]
    fn each_four_invocations_in_a_row_are_a_square() {
        let mut shader = Shader::new(Stage::Compute);
        shader.execution.workgroup = [4, 4, 1];
        let mut builder = Builder::new(shader);
        let [x, y] = [0, 1].map(|axis| builder.system(SystemValue::LocalInvocationId(axis)));
        let float = builder.alu_to(Alu::UToF, &[x], Width::W32);
        let across = Derivative {
            vertical: false,
            fine: false,
        };
        builder.one(Kind::Derivative(across, float), Width::W32);
        let address = builder.constant(0, Width::W64);
        builder.effect(Kind::Write {
            space: Space::Global,
            address,
            values: Few::new(&[x, y]),
            alignment: 4,
            access: crate::ir::Access::default(),
        });
        let mut shader = builder.finish();
        order_quads(&mut shader);
        let mut rows = Rows {
            across: 4,
            seen: Vec::new(),
        };
        run(&shader, Group::of(16), &[], &mut rows).unwrap();
        for four in rows.seen.chunks(4) {
            let [x, y] = four[0];
            assert_eq!(four, [[x, y], [x + 1, y], [x, y + 1], [x + 1, y + 1]]);
        }
        let mut all = rows.seen.clone();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 16);
    }
}
