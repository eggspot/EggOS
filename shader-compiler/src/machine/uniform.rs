//! Finds which values are the same for all invocations that run together and can be held once,
//! given what a back end can compute that way.

use crate::ir::{Kind, Label, Region, Results, Shader, Value};
use crate::passes::Divergence;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Says whether an operation's results can be made once, asking of each value whether it is held
/// once itself.
pub(crate) type Makes<'a> = dyn Fn(&Kind, Results, &dyn Fn(Value) -> bool) -> bool + 'a;

struct Placer<'a> {
    is_uniform: Vec<bool>,
    carried: BTreeMap<Label, Results>,
    is_changed: bool,
    makes: &'a Makes<'a>,
}

/// By each value, whether it is held once.
pub(crate) fn place(shader: &Shader, divergence: &Divergence, makes: &Makes<'_>) -> Vec<bool> {
    let mut placer = Placer {
        is_uniform: (0..shader.widths.len())
            .map(|index| !divergence.differs(Value(crate::ir::number(index))))
            .collect(),
        carried: BTreeMap::new(),
        is_changed: true,
        makes,
    };
    while core::mem::take(&mut placer.is_changed) {
        placer.region(&shader.body, Results::NONE);
    }
    placer.is_uniform
}

impl Placer<'_> {
    fn has(&self, value: Value) -> bool {
        self.is_uniform[value.index()]
    }

    fn deny(&mut self, results: Results) {
        for value in results.iter() {
            self.is_changed |= core::mem::take(&mut self.is_uniform[value.index()]);
        }
    }

    fn carry(&mut self, to: Results, from: &[Value]) {
        for (to, &from) in to.iter().zip(from) {
            if !self.has(from) {
                self.is_changed |= core::mem::take(&mut self.is_uniform[to.index()]);
            }
        }
    }

    fn region(&mut self, region: &Region, yielded: Results) {
        for operation in &region.operations {
            let results = operation.results;
            match &operation.kind {
                Kind::If {
                    then, otherwise, ..
                } => {
                    self.region(then, results);
                    self.region(otherwise, results);
                }
                Kind::Block { label, body } => {
                    self.carried.insert(*label, results);
                    self.region(body, results);
                }
                Kind::Loop {
                    label,
                    initial,
                    parameters,
                    body,
                } => {
                    self.carried.insert(*label, *parameters);
                    self.carry(*parameters, initial);
                    self.region(body, results);
                }
                Kind::Yield(values) => self.carry(yielded, values),
                Kind::Branch { label, values } => {
                    if let Some(&carried) = self.carried.get(label) {
                        self.carry(carried, values);
                    }
                }
                kind => {
                    if !self.is_made_scalar(kind, results) {
                        self.deny(results);
                    }
                }
            }
        }
    }
}
