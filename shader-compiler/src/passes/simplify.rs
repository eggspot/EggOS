//! Computes what is known already: arithmetic on constants, operations that change nothing,
//! equal operations done twice, branches whose way is known, loop values that never change and
//! blocks nobody leaves early.

use crate::fold::fold;
use crate::ir::{Alu, Few, Kind, Label, Operation, Region, Results, Shader, Value, Width};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::hash::{Hash, Hasher};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x100_0000_01b3;

struct Fnv(u64);

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
        }
    }
}

fn hash_of(kind: &Kind) -> u64 {
    let mut hasher = Fnv(FNV_OFFSET);
    kind.hash(&mut hasher);
    hasher.finish()
}

struct Simplifier<'a> {
    shader: &'a mut Shader,
    renamed: Vec<Value>,
    constants: Vec<Option<u64>>,
    /// The arithmetic each value comes from.
    made_by: Vec<Option<(Alu, Few)>>,
    known: BTreeMap<u64, Vec<(Kind, Results)>>,
    branches: BTreeMap<Label, u32>,
    is_changed: bool,
}

/// Makes `shader` do less, and says whether it could.
pub fn simplify(shader: &mut Shader) -> bool {
    let count = shader.widths.len();
    let mut branches = BTreeMap::new();
    shader.body.for_each(&mut |operation| {
        if let Kind::Branch { label, .. } = operation.kind {
            *branches.entry(label).or_insert(0) += 1;
        }
    });
    let mut body = core::mem::take(&mut shader.body);
    let mut simplifier = Simplifier {
        shader,
        renamed: (0..count)
            .map(|index| Value(crate::ir::number(index)))
            .collect(),
        constants: alloc::vec![None; count],
        made_by: alloc::vec![None; count],
        known: BTreeMap::new(),
        branches,
        is_changed: false,
    };
    simplifier.region(&mut body);
    let is_changed = simplifier.is_changed;
    shader.body = body;
    is_changed
}

/// What becomes of an arithmetic operation.
enum Outcome {
    Keep,
    Same(Value),
    Constant(u64),
    Instead(Alu, Few),
}

impl Simplifier<'_> {
    fn name(&self, value: Value) -> Value {
        self.renamed[value.index()]
    }

    fn constant(&self, value: Value) -> Option<u64> {
        self.constants[value.index()]
    }

    fn define(&mut self, kind: Kind, width: Width, into: &mut Vec<Operation>) -> Value {
        let results = self.shader.define([width]);
        self.renamed.push(results.first);
        self.constants.push(match kind {
            Kind::Constant(bits) => Some(bits),
            _ => None,
        });
        self.made_by.push(None);
        into.push(Operation { results, kind });
        results.first
    }

    fn region(&mut self, region: &mut Region) {
        let mut added = Vec::new();
        let operations = core::mem::take(&mut region.operations);
        let mut left = Vec::with_capacity(operations.len());
        self.operations(operations, &mut left, &mut added);
        region.operations = left;
        for hash in added {
            if let Some(entries) = self.known.get_mut(&hash) {
                entries.pop();
            }
        }
    }

    /// Simplifies `operations` onto the end of `left`; false when what follows never runs.
    fn operations(
        &mut self,
        operations: Vec<Operation>,
        left: &mut Vec<Operation>,
        added: &mut Vec<u64>,
    ) -> bool {
        let mut rest = operations.into_iter();
        while let Some(mut operation) = rest.next() {
            operation
                .kind
                .operands_mut(&mut |value| *value = self.renamed[value.index()]);
            if operation.kind.is_terminator() {
                left.push(operation);
                return false;
            }
            if operation.kind.regions().next().is_some() {
                if !self.nested(operation, left, added) {
                    self.is_changed |= rest.next().is_some();
                    if !left
                        .last()
                        .is_some_and(|operation| operation.kind.is_terminator())
                    {
                        left.push(Operation::effect(Kind::Unreachable));
                    }
                    return false;
                }
                continue;
            }
            self.plain(operation, left, added);
        }
        true
    }

    fn plain(&mut self, mut operation: Operation, left: &mut Vec<Operation>, added: &mut Vec<u64>) {
        let value = operation.results.first;
        if let Kind::Alu {
            alu,
            mut arguments,
            exact,
        } = operation.kind
        {
            let width = self.shader.width(value);
            self.put_constant_last(alu, &mut arguments);
            match self.outcome(alu, arguments, width, left) {
                Outcome::Same(same) => {
                    self.renamed[value.index()] = same;
                    self.is_changed = true;
                    return;
                }
                Outcome::Constant(bits) => {
                    operation.kind = Kind::Constant(bits);
                    self.is_changed = true;
                }
                Outcome::Instead(alu, arguments) => {
                    operation.kind = Kind::Alu {
                        alu,
                        arguments,
                        exact,
                    };
                    self.made_by[value.index()] = Some((alu, arguments));
                    self.is_changed = true;
                }
                Outcome::Keep => {
                    operation.kind = Kind::Alu {
                        alu,
                        arguments,
                        exact,
                    };
                    self.made_by[value.index()] = Some((alu, arguments));
                }
            }
        }
        if let Kind::Constant(bits) = operation.kind {
            self.constants[value.index()] = Some(bits);
        }
        if !self.is_known(&operation, added) {
            left.push(operation);
        }
    }

    /// Whether the same was computed before; its results are used then.
    fn is_known(&mut self, operation: &Operation, added: &mut Vec<u64>) -> bool {
        if !operation.kind.is_pure() || matches!(operation.kind, Kind::Undefined) {
            return false;
        }
        let results = operation.results;
        let hash = hash_of(&operation.kind);
        let entries = self.known.entry(hash).or_default();
        let shader = &*self.shader;
        let same_widths = |other: Results| {
            other.count == results.count
                && other
                    .iter()
                    .zip(results.iter())
                    .all(|(a, b)| shader.width(a) == shader.width(b))
        };
        let earlier = entries
            .iter()
            .find(|(kind, other)| *kind == operation.kind && same_widths(*other))
            .map(|&(_, results)| results);
        if let Some(earlier) = earlier {
            for (old, new) in results.iter().zip(earlier.iter()) {
                self.renamed[old.index()] = new;
            }
            self.is_changed = true;
            return true;
        }
        entries.push((operation.kind.clone(), results));
        added.push(hash);
        false
    }

    fn put_constant_last(&self, alu: Alu, arguments: &mut Few) {
        if alu.is_commutative() {
            let pair = arguments.as_mut_slice();
            let is_constant = |value: Value| self.constant(value).is_some();
            if is_constant(pair[0]) && !is_constant(pair[1]) {
                pair.swap(0, 1);
            }
        }
    }

    fn outcome(
        &mut self,
        alu: Alu,
        arguments: Few,
        width: Width,
        left: &mut Vec<Operation>,
    ) -> Outcome {
        let values = arguments.as_slice();
        let bits: Vec<Option<u64>> = values.iter().map(|&value| self.constant(value)).collect();
        if bits.iter().all(Option::is_some) {
            let known: Vec<(u64, Width)> = bits
                .iter()
                .flatten()
                .zip(values)
                .map(|(&bits, &value)| (bits, self.shader.width(value)))
                .collect();
            return Outcome::Constant(fold(alu, &known, width));
        }
        match alu {
            Alu::Select => self.select(values, &bits),
            _ if values.len() == 1 => self.unary(alu, values[0], width),
            _ => self.binary(alu, values, &bits, width, left),
        }
    }

    fn select(&self, values: &[Value], bits: &[Option<u64>]) -> Outcome {
        let &[condition, yes, no] = values else {
            return Outcome::Keep;
        };
        match bits[0] {
            Some(0) => return Outcome::Same(no),
            Some(_) => return Outcome::Same(yes),
            None => {}
        }
        if yes == no {
            return Outcome::Same(yes);
        }
        if let Some((Alu::Not, inner)) = self.made_by[condition.index()] {
            return Outcome::Instead(Alu::Select, Few::new(&[inner.as_slice()[0], no, yes]));
        }
        if self.shader.width(yes) == Width::Bool {
            match (bits[1], bits[2]) {
                (Some(1), Some(0)) => return Outcome::Same(condition),
                (Some(0), Some(1)) => return Outcome::Instead(Alu::Not, Few::new(&[condition])),
                (Some(1), None) => return Outcome::Instead(Alu::Or, Few::new(&[condition, no])),
                (None, Some(0)) => return Outcome::Instead(Alu::And, Few::new(&[condition, yes])),
                _ => {}
            }
        }
        Outcome::Keep
    }

    fn unary(&self, alu: Alu, value: Value, width: Width) -> Outcome {
        let from = self.shader.width(value);
        if matches!(alu, Alu::UToU | Alu::SToS | Alu::FToF) && from == width {
            return Outcome::Same(value);
        }
        let Some((inner, arguments)) = self.made_by[value.index()] else {
            return Outcome::Keep;
        };
        let source = arguments.as_slice()[0];
        let is_same_width = self.shader.width(source) == width;
        match (alu, inner) {
            (Alu::FNeg, Alu::FNeg) | (Alu::INeg, Alu::INeg) | (Alu::Not, Alu::Not) => {
                Outcome::Same(source)
            }
            (Alu::FAbs, Alu::FNeg | Alu::FAbs) => Outcome::Instead(Alu::FAbs, Few::new(&[source])),
            (Alu::FSaturate, Alu::FSaturate) => Outcome::Same(value),
            (Alu::Low, Alu::Join) if is_same_width => Outcome::Same(source),
            (Alu::High, Alu::Join) if is_same_width => Outcome::Same(arguments.as_slice()[1]),
            (Alu::Low | Alu::UToU, Alu::UToU | Alu::SToS)
                if is_same_width && width.bits() < from.bits() =>
            {
                Outcome::Same(source)
            }
            _ => Outcome::Keep,
        }
    }

    /// The condition behind `value` when it is a truth value written as two constants, with what
    /// it is when true and when false.
    fn chosen(&self, value: Value) -> Option<(Value, u64, u64)> {
        let (Alu::Select, arguments) = self.made_by[value.index()]? else {
            return None;
        };
        let &[condition, yes, no] = arguments.as_slice() else {
            return None;
        };
        Some((condition, self.constant(yes)?, self.constant(no)?))
    }

    fn binary(
        &mut self,
        alu: Alu,
        values: &[Value],
        bits: &[Option<u64>],
        width: Width,
        left: &mut Vec<Operation>,
    ) -> Outcome {
        let (a, b) = (values[0], values[1]);
        let operand = self.shader.width(a);
        let all_ones = operand.mask();
        if a == b {
            match alu {
                Alu::And | Alu::Or | Alu::UMin | Alu::UMax | Alu::SMin | Alu::SMax => {
                    return Outcome::Same(a);
                }
                Alu::Xor | Alu::ISub | Alu::INotEqual | Alu::ULess | Alu::SLess => {
                    return Outcome::Constant(0);
                }
                Alu::IEqual => return Outcome::Constant(1),
                _ => {}
            }
        }
        if let (Alu::IEqual | Alu::INotEqual, Some(wanted)) = (alu, bits[1])
            && let Some((condition, yes, no)) = self.chosen(a)
        {
            let holds = |bits: u64| (bits == wanted) == (alu == Alu::IEqual);
            return match (holds(yes), holds(no)) {
                (true, true) => Outcome::Constant(1),
                (false, false) => Outcome::Constant(0),
                (true, false) => Outcome::Same(condition),
                (false, true) => Outcome::Instead(Alu::Not, Few::new(&[condition])),
            };
        }
        let Some(known) = bits[1] else {
            return Outcome::Keep;
        };
        let one = crate::fold::float_bits(1.0, operand);
        match (alu, known) {
            (
                Alu::IAdd
                | Alu::ISub
                | Alu::Or
                | Alu::Xor
                | Alu::ShiftLeft
                | Alu::ShiftRight
                | Alu::ShiftRightSigned
                | Alu::UMax
                | Alu::FLoadExponent,
                0,
            )
            | (Alu::IMul | Alu::UDiv | Alu::SDiv, 1) => return Outcome::Same(a),
            (Alu::And | Alu::IMul | Alu::UMin | Alu::UMulHigh | Alu::ULess, 0) | (Alu::URem, 1) => {
                return Outcome::Constant(0);
            }
            (Alu::INotEqual, 0) if operand == Width::Bool => return Outcome::Same(a),
            (Alu::IEqual, 1) if operand == Width::Bool => return Outcome::Same(a),
            (Alu::INotEqual, 1) | (Alu::IEqual, 0) if operand == Width::Bool => {
                return Outcome::Instead(Alu::Not, Few::new(&[a]));
            }
            (Alu::And | Alu::UMin, known) if known == all_ones => return Outcome::Same(a),
            (Alu::Or | Alu::UMax, known) if known == all_ones => {
                return Outcome::Constant(all_ones);
            }
            (Alu::Xor, known) if known == all_ones => {
                return Outcome::Instead(Alu::Not, Few::new(&[a]));
            }
            (Alu::FMul | Alu::FMulZero | Alu::FDiv, known) if known == one => {
                return Outcome::Same(a);
            }
            (Alu::FAdd, known) if known == 1 << (operand.bits() - 1) => {
                return Outcome::Same(a);
            }
            (Alu::FMul, known) if known == one | 1 << (operand.bits() - 1) => {
                return Outcome::Instead(Alu::FNeg, Few::new(&[a]));
            }
            _ => {}
        }
        if known.is_power_of_two() && known > 1 {
            let shift = u64::from(known.trailing_zeros());
            let by_shift = match alu {
                Alu::IMul => Some((Alu::ShiftLeft, shift)),
                Alu::UDiv => Some((Alu::ShiftRight, shift)),
                Alu::URem => Some((Alu::And, known - 1)),
                _ => None,
            };
            if let Some((alu, amount)) = by_shift {
                let amount_width = match alu {
                    Alu::And => operand,
                    _ => Width::W32,
                };
                let amount = self.define(Kind::Constant(amount), amount_width, left);
                return Outcome::Instead(alu, Few::new(&[a, amount]));
            }
        }
        self.joined_constants(alu, a, known, width, left)
    }

    /// `(x op k) op l` as `x op (k op l)`.
    fn joined_constants(
        &mut self,
        alu: Alu,
        a: Value,
        known: u64,
        width: Width,
        left: &mut Vec<Operation>,
    ) -> Outcome {
        let is_associative = matches!(alu, Alu::IAdd | Alu::And | Alu::Or | Alu::Xor | Alu::IMul);
        if !is_associative {
            return Outcome::Keep;
        }
        let Some((inner, arguments)) = self.made_by[a.index()] else {
            return Outcome::Keep;
        };
        let &[source, first] = arguments.as_slice() else {
            return Outcome::Keep;
        };
        let Some(first) = self.constant(first).filter(|_| inner == alu) else {
            return Outcome::Keep;
        };
        let both = fold(alu, &[(first, width), (known, width)], width);
        let both = self.define(Kind::Constant(both), width, left);
        Outcome::Instead(alu, Few::new(&[source, both]))
    }

    /// Runs `region`'s operations here; what it yields when it falls through.
    fn splice(
        &mut self,
        region: Region,
        results: Results,
        left: &mut Vec<Operation>,
        added: &mut Vec<u64>,
    ) -> bool {
        self.is_changed = true;
        self.operations(region.operations, left, added);
        match left.pop_if(|last| matches!(last.kind, Kind::Yield(_))) {
            Some(Operation {
                kind: Kind::Yield(values),
                ..
            }) => {
                for (result, value) in results.iter().zip(values) {
                    self.renamed[result.index()] = value;
                }
                true
            }
            _ => false,
        }
    }

    /// An operation with regions; false when what follows it never runs.
    fn nested(
        &mut self,
        operation: Operation,
        left: &mut Vec<Operation>,
        added: &mut Vec<u64>,
    ) -> bool {
        let results = operation.results;
        match operation.kind {
            Kind::If {
                condition,
                mut then,
                mut otherwise,
            } => {
                if let Some(bits) = self.constant(condition) {
                    let taken = match bits {
                        0 => otherwise,
                        _ => then,
                    };
                    return self.splice(taken, results, left, added);
                }
                if let Some((Alu::Not, inner)) = self.made_by[condition.index()] {
                    self.is_changed = true;
                    return self.nested(
                        Operation {
                            results,
                            kind: Kind::If {
                                condition: inner.as_slice()[0],
                                then: otherwise,
                                otherwise: then,
                            },
                        },
                        left,
                        added,
                    );
                }
                self.region(&mut then);
                self.region(&mut otherwise);
                if is_empty(&then) && is_empty(&otherwise) && results.count == 0 {
                    self.is_changed = true;
                    return true;
                }
                let goes_on = then.falls_through() || otherwise.falls_through();
                self.only_way(&then, &otherwise, results);
                left.push(Operation {
                    results,
                    kind: Kind::If {
                        condition,
                        then,
                        otherwise,
                    },
                });
                goes_on
            }
            Kind::Block { label, mut body } => {
                if self.leaves(label) == 0 {
                    return self.splice(body, results, left, added);
                }
                self.region(&mut body);
                if self.leaves(label) == 1
                    && let Some(Operation {
                        kind: Kind::Branch { label: target, .. },
                        ..
                    }) = body.operations.last()
                    && *target == label
                    && let Some(Operation {
                        kind: Kind::Branch { values, .. },
                        ..
                    }) = body.operations.pop()
                {
                    self.branches.insert(label, 0);
                    self.is_changed = true;
                    left.append(&mut body.operations);
                    for (result, value) in results.iter().zip(values) {
                        self.renamed[result.index()] = value;
                    }
                    return true;
                }
                left.push(Operation {
                    results,
                    kind: Kind::Block { label, body },
                });
                true
            }
            Kind::Loop {
                label,
                initial,
                parameters,
                mut body,
            } => {
                if self.leaves(label) == 0 {
                    for (parameter, &value) in parameters.iter().zip(&initial) {
                        self.renamed[parameter.index()] = value;
                    }
                    return self.splice(body, results, left, added);
                }
                self.steady_parameters(label, &initial, parameters, &body);
                self.region(&mut body);
                let goes_on = body.falls_through();
                left.push(Operation {
                    results,
                    kind: Kind::Loop {
                        label,
                        initial,
                        parameters,
                        body,
                    },
                });
                goes_on
            }
            kind => {
                left.push(Operation { results, kind });
                true
            }
        }
    }

    fn leaves(&self, label: Label) -> u32 {
        self.branches.get(&label).copied().unwrap_or(0)
    }

    /// When only one side goes on, or both give the same, a value from outside stands for the
    /// result.
    fn only_way(&mut self, then: &Region, otherwise: &Region, results: Results) {
        let (Some(Kind::Yield(yes)), Some(Kind::Yield(no))) = (then.end(), otherwise.end()) else {
            return;
        };
        for ((result, &yes), &no) in results.iter().zip(yes).zip(no) {
            if yes == no {
                self.renamed[result.index()] = yes;
            }
        }
    }

    /// Parameters that every way round leaves as they started are what they started as.
    fn steady_parameters(
        &mut self,
        label: Label,
        initial: &[Value],
        parameters: Results,
        body: &Region,
    ) {
        let mut is_steady = alloc::vec![true; initial.len()];
        body.for_each(&mut |operation| {
            if let Kind::Branch { label: to, values } = &operation.kind
                && *to == label
            {
                for ((steady, parameter), &value) in
                    is_steady.iter_mut().zip(parameters.iter()).zip(values)
                {
                    *steady &= value == parameter;
                }
            }
        });
        for ((parameter, &value), is_steady) in parameters.iter().zip(initial).zip(is_steady) {
            if is_steady {
                self.renamed[parameter.index()] = value;
                self.constants[parameter.index()] = self.constant(value);
            }
        }
    }
}

fn is_empty(region: &Region) -> bool {
    region.operations.len() == 1 && region.falls_through()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::Builder;
    use crate::check::check;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::Stage;
    use crate::passes::remove_dead;

    fn simplified(builder: Builder) -> Shader {
        let mut shader = builder.finish();
        assert_eq!(check(&shader), Ok(()));
        while simplify(&mut shader) | remove_dead(&mut shader) {
            assert_eq!(check(&shader), Ok(()));
        }
        shader
    }

    fn operations(shader: &Shader) -> usize {
        let mut count = 0;
        shader.body.for_each(&mut |_| count += 1);
        count
    }

    #[test]
    fn a_truth_value_that_went_through_an_integer_is_itself_again() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let a = read_word(&mut builder, 0);
        let five = builder.integer(5);
        let is_less = builder.alu(Alu::ULess, &[a, five]);
        let all = builder.integer(u32::MAX);
        let zero = builder.integer(0);
        let mask = builder.select(is_less, all, zero);
        let condition = builder.is_nonzero(mask);
        let seven = builder.integer(7);
        let result = builder.select(condition, seven, a);
        write_word(&mut builder, 0, result);
        let shader = simplified(builder);
        assert_eq!(compute_words(&shader, &[3], 1), [7]);
        assert_eq!(compute_words(&shader, &[9], 1), [9]);
        let mut comparisons = 0;
        shader.body.for_each(&mut |operation| {
            if let Kind::Alu { alu, .. } = operation.kind {
                comparisons += usize::from(alu.is_comparison());
            }
        });
        assert_eq!(comparisons, 1);
    }

    #[test]
    fn a_branch_whose_way_is_known_leaves_only_that_way() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let a = builder.integer(2);
        let b = builder.integer(3);
        let done = builder.begin_block();
        let condition = builder.alu(Alu::ULess, &[a, b]);
        builder.begin_if(condition);
        let sum = builder.iadd(a, b);
        write_word(&mut builder, 0, sum);
        builder.branch(done, Vec::new());
        builder.end();
        write_word(&mut builder, 0, a);
        builder.end();
        let shader = simplified(builder);
        assert_eq!(compute_words(&shader, &[], 1), [5]);
        shader.body.for_each(&mut |operation| {
            assert!(operation.kind.regions().next().is_none());
        });
    }

    #[test]
    fn equal_work_is_done_once() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let a = read_word(&mut builder, 0);
        let b = read_word(&mut builder, 1);
        let first = builder.iadd(a, b);
        let second = builder.iadd(a, b);
        let product = builder.alu(Alu::IMul, &[first, second]);
        write_word(&mut builder, 0, product);
        let whole = operations(&builder.finish());
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let a = read_word(&mut builder, 0);
        let b = read_word(&mut builder, 1);
        let first = builder.iadd(a, b);
        let second = builder.iadd(a, b);
        let product = builder.alu(Alu::IMul, &[first, second]);
        write_word(&mut builder, 0, product);
        let shader = simplified(builder);
        assert!(operations(&shader) < whole);
        assert_eq!(compute_words(&shader, &[2, 3], 1), [25]);
    }

    #[test]
    fn a_loop_value_that_stays_the_same_is_no_loop_value() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let zero = builder.integer(0);
        let step = read_word(&mut builder, 0);
        let (again, values) = builder.begin_loop(vec![zero, step]);
        let [at, by] = [0, 1].map(|index| values.get(index).unwrap());
        let next = builder.iadd(at, by);
        let limit = builder.integer(100);
        let goes_on = builder.alu(Alu::ULess, &[next, limit]);
        builder.begin_if(goes_on);
        builder.branch(again, vec![next, by]);
        builder.end();
        builder.effect(Kind::Yield(vec![next]));
        let results = builder.end_with([Width::W32]);
        write_word(&mut builder, 0, results.first);
        let shader = simplified(builder);
        assert_eq!(compute_words(&shader, &[30], 1), [120]);
        shader.body.for_each(&mut |operation| {
            if let Kind::Loop { initial, .. } = &operation.kind {
                assert_eq!(initial.len(), 1);
            }
        });
    }
}
