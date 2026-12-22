//! Drops what nobody uses: operations without effect, and the results and loop values that
//! nothing needs.

use crate::ir::{Kind, Label, Operation, Region, Results, Shader, Value};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// What a value comes from: what must be kept for it.
#[derive(Clone)]
enum Source {
    None,
    /// The results of the operation with this number.
    Operation(u32),
    /// A result or a loop value, by its place in `carried`.
    Carried(u32),
}

struct Marker {
    sources: Vec<Source>,
    operands: Vec<Vec<Value>>,
    carried: Vec<Vec<Value>>,
    is_needed: Vec<bool>,
    waiting: Vec<Value>,
}

#[derive(Clone, Copy)]
struct Carried {
    first: u32,
    count: u32,
}

impl Marker {
    fn need(&mut self, value: Value) {
        if !core::mem::replace(&mut self.is_needed[value.index()], true) {
            self.waiting.push(value);
        }
    }

    fn carry(&mut self, results: Results) -> Carried {
        let first = crate::ir::number(self.carried.len());
        for (index, value) in (first..).zip(results.iter()) {
            self.sources[value.index()] = Source::Carried(index);
            self.carried.push(Vec::new());
        }
        Carried {
            first,
            count: results.count,
        }
    }

    fn feed(&mut self, carried: Carried, values: &[Value]) {
        for (index, &value) in (carried.first..carried.first + carried.count).zip(values) {
            self.carried[index as usize].push(value);
        }
    }

    fn region(&mut self, region: &Region, yielded: Carried, labels: &mut Vec<(Label, Carried)>) {
        for operation in &region.operations {
            let kind = &operation.kind;
            match kind {
                Kind::If {
                    condition,
                    then,
                    otherwise,
                } => {
                    self.need(*condition);
                    let results = self.carry(operation.results);
                    self.region(then, results, labels);
                    self.region(otherwise, results, labels);
                }
                Kind::Block { label, body } => {
                    let results = self.carry(operation.results);
                    labels.push((*label, results));
                    self.region(body, results, labels);
                    labels.pop();
                }
                Kind::Loop {
                    label,
                    initial,
                    parameters,
                    body,
                } => {
                    let results = self.carry(operation.results);
                    let around = self.carry(*parameters);
                    self.feed(around, initial);
                    labels.push((*label, around));
                    self.region(body, results, labels);
                    labels.pop();
                }
                Kind::Yield(values) => self.feed(yielded, values),
                Kind::Branch { label, values } => {
                    if let Some(&(_, carried)) = labels.iter().rev().find(|(open, _)| open == label)
                    {
                        self.feed(carried, values);
                    }
                }
                _ if kind.is_removable() => {
                    let number = crate::ir::number(self.operands.len());
                    let mut operands = Vec::new();
                    kind.operands(&mut |&value| operands.push(value));
                    self.operands.push(operands);
                    for value in operation.results.iter() {
                        self.sources[value.index()] = Source::Operation(number);
                    }
                }
                _ => kind.operands(&mut |&value| self.need(value)),
            }
        }
    }

    fn follow(&mut self) {
        while let Some(value) = self.waiting.pop() {
            let from = match self.sources[value.index()] {
                Source::None => continue,
                Source::Operation(number) => core::mem::take(&mut self.operands[number as usize]),
                Source::Carried(number) => core::mem::take(&mut self.carried[number as usize]),
            };
            for value in from {
                self.need(value);
            }
        }
    }
}

struct Sweeper<'a> {
    shader: &'a mut Shader,
    is_needed: Vec<bool>,
    renamed: Vec<Value>,
    is_changed: bool,
}

impl Sweeper<'_> {
    fn needs(&self, value: Value) -> bool {
        self.is_needed[value.index()]
    }

    /// `results` without the ones nobody needs, and which of them stay.
    fn thinned(&mut self, results: Results) -> (Results, Vec<bool>) {
        let kept: Vec<bool> = results.iter().map(|value| self.needs(value)).collect();
        if kept.iter().all(|&kept| kept) {
            return (results, kept);
        }
        self.is_changed = true;
        let widths: Vec<_> = results
            .iter()
            .filter(|&value| self.needs(value))
            .map(|value| self.shader.width(value))
            .collect();
        let thinned = self.shader.define(widths);
        self.renamed.extend(thinned.iter());
        self.is_needed
            .extend(core::iter::repeat_n(true, thinned.count as usize));
        let mut next = thinned.iter();
        for (value, _) in results.iter().zip(&kept).filter(|&(_, &kept)| kept) {
            if let Some(new) = next.next() {
                self.renamed[value.index()] = new;
            }
        }
        (thinned, kept)
    }

    fn region(
        &mut self,
        region: &mut Region,
        yielded: &[bool],
        labels: &mut BTreeMap<Label, Vec<bool>>,
    ) {
        let operations = core::mem::take(&mut region.operations);
        let mut left = Vec::with_capacity(operations.len());
        for mut operation in operations {
            let is_used = operation.results.iter().any(|value| self.needs(value));
            if operation.kind.is_removable() && !is_used {
                self.is_changed = true;
                continue;
            }
            match &mut operation.kind {
                Kind::Yield(values) => thin(values, yielded),
                Kind::Branch { label, values } => {
                    if let Some(kept) = labels.get(label) {
                        thin(values, kept);
                    }
                }
                _ => {}
            }
            operation
                .kind
                .operands_mut(&mut |value| *value = self.renamed[value.index()]);
            self.nested(&mut operation, labels);
            left.push(operation);
        }
        region.operations = left;
    }

    fn nested(&mut self, operation: &mut Operation, labels: &mut BTreeMap<Label, Vec<bool>>) {
        if operation.kind.regions().next().is_none() {
            return;
        }
        let (results, kept) = self.thinned(operation.results);
        operation.results = results;
        match &mut operation.kind {
            Kind::If {
                then, otherwise, ..
            } => {
                self.region(then, &kept, labels);
                self.region(otherwise, &kept, labels);
            }
            Kind::Block { label, body } => {
                labels.insert(*label, kept.clone());
                self.region(body, &kept, labels);
            }
            Kind::Loop {
                label,
                initial,
                parameters,
                body,
            } => {
                let (thinned, around) = self.thinned(*parameters);
                *parameters = thinned;
                thin(initial, &around);
                labels.insert(*label, around);
                self.region(body, &kept, labels);
            }
            _ => {}
        }
    }
}

fn thin(values: &mut Vec<Value>, kept: &[bool]) {
    let mut places = kept.iter();
    values.retain(|_| places.next().is_none_or(|&kept| kept));
}

/// Drops what no effect of `shader` needs, and says whether there was any.
pub fn remove_dead(shader: &mut Shader) -> bool {
    let count = shader.widths.len();
    let mut marker = Marker {
        sources: alloc::vec![Source::None; count],
        operands: Vec::new(),
        carried: Vec::new(),
        is_needed: alloc::vec![false; count],
        waiting: Vec::new(),
    };
    let nothing = Carried { first: 0, count: 0 };
    marker.region(&shader.body, nothing, &mut Vec::new());
    marker.follow();
    let mut body = core::mem::take(&mut shader.body);
    let mut sweeper = Sweeper {
        is_needed: marker.is_needed,
        renamed: (0..count)
            .map(|index| Value(crate::ir::number(index)))
            .collect(),
        is_changed: false,
        shader,
    };
    sweeper.region(&mut body, &[], &mut BTreeMap::new());
    let is_changed = sweeper.is_changed;
    shader.body = body;
    is_changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::check::check;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::{Alu, Stage, Width};

    #[test]
    fn a_loop_value_only_the_loop_itself_uses_is_dropped() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let zero = builder.integer(0);
        let count = read_word(&mut builder, 0);
        let (again, values) = builder.begin_loop(vec![zero, zero, zero]);
        let [at, wasted, sum] = [0, 1, 2].map(|index| values.get(index).unwrap());
        let one = builder.integer(1);
        let next = builder.iadd(at, one);
        let more_wasted = builder.iadd(wasted, next);
        let more = builder.iadd(sum, at);
        let goes_on = builder.alu(Alu::ULess, &[next, count]);
        builder.begin_if(goes_on);
        builder.branch(again, vec![next, more_wasted, more]);
        builder.end();
        builder.effect(Kind::Yield(vec![wasted, more]));
        let results = builder.end_with([Width::W32, Width::W32]);
        write_word(&mut builder, 0, results.get(1).unwrap());
        let mut shader = builder.finish();
        let expected = compute_words(&shader, &[5], 1);
        assert_eq!(expected, [10]);
        assert!(remove_dead(&mut shader));
        assert_eq!(check(&shader), Ok(()));
        assert_eq!(compute_words(&shader, &[5], 1), expected);
        let mut parameters = 0;
        shader.body.for_each(&mut |operation| {
            if let Kind::Loop { parameters: of, .. } = &operation.kind {
                parameters = of.count;
            }
        });
        assert_eq!(parameters, 2);
        assert!(!remove_dead(&mut shader));
    }
}
