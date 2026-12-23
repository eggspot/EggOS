//! What the back ends ask about a region before they write its branches.

use crate::ir::{Kind, Label, Operation, Region, Value};
use alloc::vec::Vec;

/// How often `region` branches to `label`.
pub(crate) fn branches_to(label: Label, region: &Region) -> usize {
    let mut count = 0;
    region.for_each(&mut |operation| {
        if matches!(&operation.kind, Kind::Branch { label: to, .. } if *to == label) {
            count += 1;
        }
    });
    count
}

/// Whether a region does nothing and gives nothing.
pub(crate) fn is_empty(region: &Region) -> bool {
    region
        .operations
        .iter()
        .all(|operation| matches!(&operation.kind, Kind::Yield(values) if values.is_empty()))
}

/// A loop whose last branch decides whether to go round again.
pub(crate) struct LastTurn<'a> {
    pub condition: Value,
    /// Whether the lanes for which the condition holds go round.
    pub goes_round_when: bool,
    /// What every lane does before.
    pub first: &'a [Operation],
    /// What only the lanes that go round do.
    pub rest: &'a [Operation],
    pub again: &'a [Value],
    /// What the loop gives the lanes that leave.
    pub results: Vec<Value>,
}

/// What a side of a branch that only hands on values gives.
fn handed_on(region: &Region) -> Option<&[Value]> {
    match &region.operations[..] {
        [] => Some(&[]),
        [only] => match &only.kind {
            Kind::Yield(values) => Some(values),
            _ => None,
        },
        _ => None,
    }
}

/// The last branch of a loop's `body`, where it decides between leaving and `label`.
pub(crate) fn last_turn(label: Label, body: &Region) -> Option<LastTurn<'_>> {
    let (last, first) = body.operations.split_last()?;
    let (branch, first, given): (_, _, &[Value]) = match &last.kind {
        Kind::Yield(values) => {
            let (branch, first) = first.split_last()?;
            (branch, first, values)
        }
        _ => (last, first, &[]),
    };
    let Kind::If {
        condition,
        then,
        otherwise,
    } = &branch.kind
    else {
        return None;
    };
    for (goes_round_when, round, out) in [(true, then, otherwise), (false, otherwise, then)] {
        let Some((turn, rest)) = round.operations.split_last() else {
            continue;
        };
        let Kind::Branch { label: to, values } = &turn.kind else {
            continue;
        };
        if *to != label {
            continue;
        }
        let left = handed_on(out)?;
        let results = given.iter().map(|&value| {
            let place = branch.results.iter().position(|result| result == value);
            place.map_or(value, |place| left[place])
        });
        return Some(LastTurn {
            condition: *condition,
            goes_round_when,
            first,
            rest,
            again: values,
            results: results.collect(),
        });
    }
    None
}
