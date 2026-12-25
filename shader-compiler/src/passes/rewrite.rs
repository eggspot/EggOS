//! Goes through a shader and writes it again, an operation at a time, with others in place of
//! some: what the lowering passes share.

use crate::builder::Builder;
use crate::ir::{Kind, Operation, Region, Results, Shader, Value, Width};
use alloc::vec::Vec;

/// What a pass does to each operation.
pub(crate) trait Rewriter {
    /// Writes to `builder` what `kind` needs before it, and gives back what stands in its place
    /// with the same results; `None` when nothing does because it was an effect now written
    /// otherwise.
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind>;

    /// The same for an operation whose results are written as other values: they are given back
    /// in order. `None` leaves it to [`Rewriter::rewrite`].
    fn replace(
        &mut self,
        _builder: &mut Builder,
        _kind: &Kind,
        _widths: &[Width],
    ) -> Option<Vec<Value>> {
        None
    }
}

struct Pass<'a, R> {
    rewriter: &'a mut R,
    renamed: Vec<Value>,
}

/// Has `rewriter` go through every operation of `shader`.
pub(crate) fn rewrite<R: Rewriter>(shader: &mut Shader, rewriter: &mut R) {
    let body = core::mem::take(&mut shader.body);
    let taken = core::mem::replace(shader, Shader::new(shader.stage));
    let mut pass = Pass {
        renamed: (0..taken.widths.len())
            .map(|index| Value(crate::ir::number(index)))
            .collect(),
        rewriter,
    };
    let mut builder = Builder::new(taken);
    pass.region(&mut builder, body);
    *shader = builder.finish();
}

/// Writes the operations of `body`, whose values are the builder's shader's own, where `builder`
/// is, as `rewriter` has them.
pub(crate) fn rewrite_into<R: Rewriter>(builder: &mut Builder, body: Region, rewriter: &mut R) {
    let mut pass = Pass {
        renamed: (0..builder.shader().widths.len())
            .map(|index| Value(crate::ir::number(index)))
            .collect(),
        rewriter,
    };
    pass.region(builder, body);
}

impl<R: Rewriter> Pass<'_, R> {
    fn region(&mut self, builder: &mut Builder, region: Region) {
        for operation in region.operations {
            self.operation(builder, operation);
        }
    }

    fn nested(&mut self, builder: &mut Builder, region: Region) -> Region {
        builder.enter();
        self.region(builder, region);
        builder.leave()
    }

    fn operation(&mut self, builder: &mut Builder, operation: Operation) {
        let Operation { results, mut kind } = operation;
        kind.operands_mut(&mut |value| {
            if let Some(&new) = self.renamed.get(value.index()) {
                *value = new;
            }
        });
        for inner in kind.regions_mut() {
            let region = core::mem::take(inner);
            *inner = self.nested(builder, region);
        }
        let widths: Vec<Width> = results.iter().map(|value| builder.width(value)).collect();
        if let Some(values) = self.rewriter.replace(builder, &kind, &widths) {
            self.rename(results, &values);
            return;
        }
        if let Some(kind) = self.rewriter.rewrite(builder, kind) {
            builder.push(Operation { results, kind });
        }
    }

    fn rename(&mut self, results: Results, values: &[Value]) {
        for (old, &new) in results.iter().zip(values) {
            self.renamed[old.index()] = new;
        }
    }
}
