//! Local arrays whose every element is named by a constant become plain values: the front ends
//! write each register and variable as such an array and leave SSA to this pass.

use crate::ir::{Kind, Label, Operation, Region, Results, Shader, Value, Width};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

const NOT_WRITTEN: Value = Value(u32::MAX);

struct Promotion<'a> {
    shader: &'a mut Shader,
    /// Each promoted element's place in `current`, by local then element.
    first_cell: Vec<Option<u32>>,
    cell_widths: Vec<Width>,
    constants: Vec<Option<u64>>,
    current: Vec<Value>,
    renamed: Vec<Value>,
    /// The elements each open block's results or loop's parameters carry.
    carried: BTreeMap<Label, Vec<u32>>,
}

/// Turns the locals that are only read and written at constant places into values, and says
/// whether there were any.
pub fn promote_locals(shader: &mut Shader) -> bool {
    let constants = shader.constants();
    let mut is_indexed: Vec<bool> = shader
        .locals
        .iter()
        .map(|local| local.length == 0)
        .collect();
    let mut is_used = alloc::vec![false; shader.locals.len()];
    shader.body.for_each(&mut |operation| {
        let (Kind::ReadLocal { local, index } | Kind::WriteLocal { local, index, .. }) =
            operation.kind
        else {
            return;
        };
        let place = local.0 as usize;
        is_used[place] = true;
        let length = u64::from(shader.locals[place].length);
        if constants[index.index()].is_none_or(|index| index >= length) {
            is_indexed[place] = true;
        }
    });
    let mut cell_widths = Vec::new();
    let first_cell: Vec<Option<u32>> = shader
        .locals
        .iter()
        .zip(is_indexed.iter().zip(&is_used))
        .map(|(local, (&is_indexed, &is_used))| {
            (is_used && !is_indexed).then(|| {
                let first = crate::ir::number(cell_widths.len());
                cell_widths.extend(core::iter::repeat_n(local.width, local.length as usize));
                first
            })
        })
        .collect();
    if cell_widths.is_empty() {
        return false;
    }
    let renamed = (0..shader.widths.len())
        .map(|index| Value(crate::ir::number(index)))
        .collect();
    let mut body = core::mem::take(&mut shader.body);
    let mut promotion = Promotion {
        current: alloc::vec![NOT_WRITTEN; cell_widths.len()],
        first_cell,
        cell_widths,
        constants,
        renamed,
        carried: BTreeMap::new(),
        shader,
    };
    promotion.region(&mut body);
    promotion.shader.body = body;
    true
}

impl Promotion<'_> {
    fn cell(&self, kind: &Kind) -> Option<usize> {
        let (Kind::ReadLocal { local, index } | Kind::WriteLocal { local, index, .. }) = kind
        else {
            return None;
        };
        let first = self.first_cell[local.0 as usize]?;
        let place = self.constants[index.index()]?;
        usize::try_from(place)
            .ok()
            .map(|place| first as usize + place)
    }

    fn written_in(&self, region: &Region, written: &mut Vec<u32>) {
        region.for_each(&mut |operation| {
            if matches!(operation.kind, Kind::WriteLocal { .. })
                && let Some(cell) = self.cell(&operation.kind)
            {
                written.push(crate::ir::number(cell));
            }
        });
    }

    fn written(&self, kind: &Kind) -> Vec<u32> {
        let mut written = Vec::new();
        for region in kind.regions() {
            self.written_in(region, &mut written);
        }
        written.sort_unstable();
        written.dedup();
        written
    }

    /// The value of `cell`, one nobody relies on when nothing wrote it yet.
    fn value_of(&mut self, cell: usize, before: &mut Vec<Operation>) -> Value {
        if self.current[cell] == NOT_WRITTEN {
            let results = self.shader.define([self.cell_widths[cell]]);
            self.note_new(results);
            before.push(Operation {
                results,
                kind: Kind::Undefined,
            });
            return results.first;
        }
        self.current[cell]
    }

    fn note_new(&mut self, results: Results) {
        self.renamed.extend(results.iter());
        self.constants
            .extend(core::iter::repeat_n(None, results.count as usize));
    }

    /// `old` results and one more for each of `cells`, numbered anew.
    fn widened(&mut self, old: Results, cells: &[u32]) -> Results {
        let widths: Vec<Width> = old
            .iter()
            .map(|value| self.shader.width(value))
            .chain(cells.iter().map(|&cell| self.cell_widths[cell as usize]))
            .collect();
        let results = self.shader.define(widths);
        self.note_new(results);
        for (old, new) in old.iter().zip(results.iter()) {
            self.renamed[old.index()] = new;
        }
        results
    }

    fn append(&mut self, cells: &[u32], values: &mut Vec<Value>, before: &mut Vec<Operation>) {
        for &cell in cells {
            let value = self.value_of(cell as usize, before);
            values.push(value);
        }
    }

    fn take_over(&mut self, cells: &[u32], results: Results, old_count: u32) {
        for (&cell, value) in cells.iter().zip(results.iter().skip(old_count as usize)) {
            self.current[cell as usize] = value;
        }
    }

    fn saved(&self, cells: &[u32]) -> Vec<Value> {
        cells
            .iter()
            .map(|&cell| self.current[cell as usize])
            .collect()
    }

    fn restore(&mut self, cells: &[u32], values: &[Value]) {
        for (&cell, &value) in cells.iter().zip(values) {
            self.current[cell as usize] = value;
        }
    }

    fn region(&mut self, region: &mut Region) {
        self.region_yielding(region, &[]);
    }

    /// Promotes inside `region`, whose yield carries `cells` out.
    fn region_yielding(&mut self, region: &mut Region, cells: &[u32]) {
        let operations = core::mem::take(&mut region.operations);
        let mut kept = Vec::with_capacity(operations.len());
        for mut operation in operations {
            operation
                .kind
                .operands_mut(&mut |value| *value = self.renamed[value.index()]);
            if let Some(cell) = self.cell(&operation.kind) {
                match operation.kind {
                    Kind::WriteLocal { value, .. } => self.current[cell] = value,
                    _ => {
                        let value = self.value_of(cell, &mut kept);
                        self.renamed[operation.results.first.index()] = value;
                    }
                }
                continue;
            }
            self.operation(&mut operation, cells, &mut kept);
            kept.push(operation);
        }
        region.operations = kept;
    }

    fn operation(
        &mut self,
        operation: &mut Operation,
        yielded: &[u32],
        before: &mut Vec<Operation>,
    ) {
        let cells = self.written(&operation.kind);
        let old_count = operation.results.count;
        let entry = self.saved(&cells);
        match &mut operation.kind {
            Kind::If {
                then, otherwise, ..
            } => {
                self.region_yielding(then, &cells);
                self.restore(&cells, &entry);
                self.region_yielding(otherwise, &cells);
            }
            Kind::Block { label, body } => {
                self.carried.insert(*label, cells.clone());
                self.region_yielding(body, &cells);
            }
            Kind::Loop {
                label,
                initial,
                parameters,
                body,
            } => {
                self.append(&cells, initial, before);
                let old_parameters = parameters.count;
                *parameters = self.widened(*parameters, &cells);
                self.take_over(&cells, *parameters, old_parameters);
                self.carried.insert(*label, cells.clone());
                self.region_yielding(body, &cells);
            }
            Kind::Yield(values) => {
                self.append(yielded, values, before);
                return;
            }
            Kind::Branch { label, values } => {
                let carried = self.carried.get(label).cloned().unwrap_or_default();
                self.append(&carried, values, before);
                return;
            }
            _ => return,
        }
        operation.results = self.widened(operation.results, &cells);
        self.take_over(&cells, operation.results, old_count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::check::check;
    use crate::evaluate::compute_words;
    use crate::ir::{Alu, Stage};

    fn count(shader: &Shader, wanted: fn(&Kind) -> bool) -> usize {
        let mut found = 0;
        shader
            .body
            .for_each(&mut |operation| found += usize::from(wanted(&operation.kind)));
        found
    }

    #[test]
    fn a_variable_written_in_a_loop_and_an_if_becomes_values() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let zero = builder.integer(0);
        let ten = builder.integer(10);
        let counter = builder.local(Width::W32, 1);
        let sum = builder.local(Width::W32, 1);
        builder.write_local(counter, zero, zero);
        builder.write_local(sum, zero, zero);
        let done = builder.begin_block();
        let (again, _) = builder.begin_loop(Vec::new());
        let at = builder.read_local(counter, zero);
        let is_past = builder.alu(Alu::ULess, &[at, ten]);
        let is_past = builder.not(is_past);
        builder.begin_if(is_past);
        builder.branch(done, Vec::new());
        builder.end();
        let one = builder.integer(1);
        let low = builder.alu(Alu::And, &[at, one]);
        let is_odd = builder.is_nonzero(low);
        builder.begin_if(is_odd);
        let so_far = builder.read_local(sum, zero);
        let more = builder.iadd(so_far, at);
        builder.write_local(sum, zero, more);
        builder.end();
        let next = builder.iadd(at, one);
        builder.write_local(counter, zero, next);
        builder.branch(again, Vec::new());
        builder.end();
        builder.end();
        let result = builder.read_local(sum, zero);
        crate::evaluate::write_word(&mut builder, 0, result);
        let mut shader = builder.finish();
        assert!(promote_locals(&mut shader));
        assert_eq!(check(&shader), Ok(()));
        assert_eq!(
            count(&shader, |kind| matches!(
                kind,
                Kind::ReadLocal { .. } | Kind::WriteLocal { .. }
            )),
            0
        );
        assert_eq!(compute_words(&shader, &[], 1), [25]);
    }

    #[test]
    fn an_array_indexed_by_a_value_stays() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let zero = builder.integer(0);
        let array = builder.local(Width::W32, 4);
        let index = crate::evaluate::read_word(&mut builder, 0);
        let nine = builder.integer(9);
        builder.write_local(array, index, nine);
        let element = builder.read_local(array, zero);
        crate::evaluate::write_word(&mut builder, 0, element);
        let mut shader = builder.finish();
        assert!(!promote_locals(&mut shader));
        assert_eq!(compute_words(&shader, &[0], 1), [9]);
    }
}
