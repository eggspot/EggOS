//! Branches and loops. Every lane has a place of its own in the program; where lanes went
//! different ways they wait for each other at a meeting point, which each of them notes before
//! and crosses off when it goes somewhere further out.

use super::instruction::{NvidiaInstruction, Opcode, SCALAR, Truth};
use super::select::{Held, Selector, words_of};
use crate::ir::{Kind, Label, Operation, Region, Results, Value};
use crate::machine::{Register, Step};
use alloc::vec::Vec;

/// A place of the program, before the block it starts is known.
pub(super) type Mark = u32;

/// How many meeting points the hardware has.
const MEETING_POINTS: u8 = 16;

/// Something lanes branch to the end of, or round again.
#[derive(Debug, Clone)]
struct Around {
    label: Label,
    /// Where a branch to the label goes.
    goal: Mark,
    /// How many meeting points are still ahead of a lane there.
    ahead: u8,
    /// Where what a branch brings goes.
    carried: Vec<Register>,
}

/// The program's marks and ways between them so far.
#[derive(Debug, Default)]
pub(super) struct Flow {
    marks: Vec<Option<u32>>,
    /// From a block to a mark.
    ways: Vec<(u32, Mark)>,
    around: Vec<Around>,
    depth: u8,
    /// How many meeting points the lanes that run have ahead of them.
    ahead: u8,
    /// How many branches around this place have lanes on both sides.
    sides: u32,
    pub most_barriers: u8,
}

impl Flow {
    /// Whether other lanes may be on another side of a branch now.
    pub(super) const fn is_apart(&self) -> bool {
        self.sides > 0
    }
}

/// How often `region` branches to `label`.
fn branches_to(label: Label, region: &Region) -> usize {
    let mut count = 0;
    region.for_each(&mut |operation| {
        if matches!(&operation.kind, Kind::Branch { label: to, .. } if *to == label) {
            count += 1;
        }
    });
    count
}

/// Whether a region does nothing and gives nothing.
fn is_empty(region: &Region) -> bool {
    region
        .operations
        .iter()
        .all(|operation| matches!(&operation.kind, Kind::Yield(values) if values.is_empty()))
}

/// A loop whose last branch decides whether to go round again.
struct LastTurn<'a> {
    condition: Value,
    /// Whether the lanes for which the condition holds go round.
    goes_round_when: bool,
    /// What every lane does before.
    first: &'a [Operation],
    /// What only the lanes that go round do.
    rest: &'a [Operation],
    again: &'a [Value],
    /// What the loop gives the lanes that leave.
    results: Vec<Value>,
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

fn last_turn(label: Label, body: &Region) -> Option<LastTurn<'_>> {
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

impl Selector<'_> {
    fn mark_ahead(&mut self) -> Mark {
        self.flow.marks.push(None);
        crate::ir::number(self.flow.marks.len()) - 1
    }

    /// Notes that lanes come from here to `mark`.
    fn goes(&mut self, mark: Mark) {
        let from = self.program.current();
        self.flow.ways.push((from, mark));
    }

    fn begin(&mut self, mark: Mark) {
        let block = self.program.begin(self.flow.depth);
        self.flow.marks[mark as usize] = Some(block);
    }

    /// Starts the block after an instruction that ends one but doesn't always jump.
    fn go_on(&mut self) {
        let mark = self.mark_ahead();
        self.goes(mark);
        self.begin(mark);
    }

    fn jump(&mut self, mark: Mark) {
        self.push(NvidiaInstruction::jump(Opcode::Jump, mark, Truth::ALWAYS));
        self.goes(mark);
    }

    /// Has the lanes of `guard` go to `mark` and the others go on here.
    fn jump_where(&mut self, guard: Truth, mark: Mark) {
        self.push(NvidiaInstruction::jump(Opcode::Jump, mark, guard));
        self.goes(mark);
        self.go_on();
    }

    /// Has the lanes that run now meet again at `mark`.
    fn open(&mut self, mark: Mark) {
        let number = self.flow.ahead;
        if number >= MEETING_POINTS {
            self.unsupported("branches this deep that lanes take apart");
            return;
        }
        self.flow.ahead += 1;
        self.flow.most_barriers = self.flow.most_barriers.max(self.flow.ahead);
        self.push(NvidiaInstruction::jump(
            Opcode::Open(number),
            mark,
            Truth::ALWAYS,
        ));
        self.go_on();
    }

    /// Waits for the lanes that noted the meeting point after the first `ahead` ones.
    fn meet(&mut self, ahead: u8) {
        self.flow.ahead = ahead;
        self.push(NvidiaInstruction::new(Opcode::Meet(ahead), None, &[]));
        self.go_on();
    }

    /// Crosses the lanes of `guard` off all meeting points after the first `ahead` ones.
    fn cross_off(&mut self, ahead: u8, guard: Truth) {
        for number in (ahead..self.flow.ahead).rev() {
            let mut own = NvidiaInstruction::new(Opcode::Leave(number), None, &[]);
            own.guard = guard;
            self.push(own);
            self.go_on();
        }
    }

    /// New registers for what a branch, a block or a loop carries.
    fn carriers(&mut self, values: Results) -> Vec<Register> {
        values
            .iter()
            .map(|value| {
                let words = words_of(self.width(value));
                let file = self.file_of(value);
                let register = self.register(file, words);
                self.hold(
                    value,
                    match file {
                        SCALAR => Held::Scalar(register),
                        _ => Held::Vector(register),
                    },
                );
                register
            })
            .collect()
    }

    fn carry(&mut self, to: &[Register], values: &[Value]) {
        let words: Vec<_> = values.iter().map(|&value| self.words(value)).collect();
        let mut moves = Vec::with_capacity(to.len());
        for (to, words) in to.iter().zip(&words) {
            for (word, &from) in (0..).zip(words) {
                self.move_word(&mut moves, to.part(word, 1), from);
            }
        }
        self.moves(moves);
    }

    /// Writes `operations`, whose results go to `to`, and says whether lanes come out at their
    /// end.
    fn operations(&mut self, operations: &[Operation], to: &[Register]) -> bool {
        for operation in operations {
            match &operation.kind {
                Kind::Yield(values) => self.carry(to, values),
                Kind::Branch { label, values } => {
                    self.leave(*label, values);
                    return false;
                }
                Kind::Return | Kind::Unreachable => {}
                _ => self.operation(operation),
            }
        }
        true
    }

    fn region(&mut self, region: &Region, to: &[Register]) -> bool {
        let known = self.loaded.len();
        let comes_out = self.operations(&region.operations, to);
        self.loaded.truncate(known);
        comes_out
    }

    pub(super) fn body(&mut self) {
        let shader = self.shader;
        self.region(&shader.body, &[]);
    }

    pub(super) fn flow_operation(&mut self, operation: &Operation) {
        let to = self.carriers(operation.results);
        match &operation.kind {
            Kind::If {
                condition,
                then,
                otherwise,
            } => self.branch(&to, *condition, then, otherwise),
            Kind::Block { label, body } => self.block(&to, *label, body),
            Kind::Loop {
                label,
                initial,
                parameters,
                body,
            } => self.repeat(&to, *label, (initial, *parameters), body),
            _ => {}
        }
    }

    fn branch(&mut self, to: &[Register], condition: Value, then: &Region, otherwise: &Region) {
        let is_parted = self.divergence.differs(condition);
        let mask = self.mask(condition);
        let (first, second, skips) = match is_empty(then) {
            true => (otherwise, then, mask),
            false => (then, otherwise, mask.not()),
        };
        let has_other = !is_empty(second);
        let ahead = self.flow.ahead;
        let end = self.mark_ahead();
        let other = if has_other { self.mark_ahead() } else { end };
        if is_parted {
            self.open(end);
        }
        self.jump_where(skips, other);
        self.flow.sides += u32::from(is_parted);
        if self.region(first, to) {
            match has_other {
                true => self.jump(end),
                false => self.goes(end),
            }
        }
        if has_other {
            self.begin(other);
            if self.region(second, to) {
                self.goes(end);
            }
        }
        self.flow.sides -= u32::from(is_parted);
        self.begin(end);
        if is_parted {
            self.meet(ahead);
        }
    }

    fn block(&mut self, to: &[Register], label: Label, body: &Region) {
        if branches_to(label, body) == 0 {
            self.region(body, to);
            return;
        }
        let is_parted = self.divergence.parts(label);
        let ahead = self.flow.ahead;
        let end = self.mark_ahead();
        if is_parted {
            self.open(end);
        }
        self.flow.around.push(Around {
            label,
            goal: end,
            ahead: self.flow.ahead,
            carried: to.to_vec(),
        });
        if self.region(body, to) {
            self.goes(end);
        }
        self.flow.around.pop();
        self.begin(end);
        if is_parted {
            self.meet(ahead);
        }
    }

    fn repeat(
        &mut self,
        to: &[Register],
        label: Label,
        (initial, parameters): (&[Value], Results),
        body: &Region,
    ) {
        let is_parted = self.divergence.parts(label);
        let last_turn = last_turn(label, body);
        let turns = branches_to(label, body);
        let meets_each_time = is_parted && turns > usize::from(last_turn.is_some());
        let ahead = self.flow.ahead;
        let [head, latch, end] = core::array::from_fn(|_| self.mark_ahead());
        let carriers = self.carriers(parameters);
        self.carry(&carriers, initial);
        if is_parted {
            self.open(end);
        }
        let outside = self.flow.ahead;
        self.goes(head);
        self.flow.depth += 1;
        self.begin(head);
        if meets_each_time {
            self.open(latch);
        }
        self.flow.around.push(Around {
            label,
            goal: latch,
            ahead: self.flow.ahead,
            carried: carriers.clone(),
        });
        let known = self.loaded.len();
        match last_turn {
            Some(turn) => self.turn_or_leave(&turn, to, &carriers, (latch, end, outside)),
            None => {
                if self.operations(&body.operations, to) {
                    self.cross_off(outside, Truth::ALWAYS);
                    self.jump(end);
                }
            }
        }
        self.loaded.truncate(known);
        self.flow.around.pop();
        self.begin(latch);
        if meets_each_time {
            self.meet(outside);
        }
        if turns > 0 {
            self.jump(head);
        }
        self.flow.depth -= 1;
        self.begin(end);
        if is_parted {
            self.meet(ahead);
        }
    }

    /// The body of a loop whose last branch leaves it or goes round again.
    fn turn_or_leave(
        &mut self,
        turn: &LastTurn<'_>,
        to: &[Register],
        carriers: &[Register],
        (latch, end, outside): (Mark, Mark, u8),
    ) {
        if !self.operations(turn.first, &[]) {
            return;
        }
        let mask = self.mask(turn.condition);
        self.carry(to, &turn.results);
        let leaves = match turn.goes_round_when {
            true => mask.not(),
            false => mask,
        };
        self.cross_off(outside, leaves);
        self.jump_where(leaves, end);
        if self.operations(turn.rest, &[]) {
            self.carry(carriers, turn.again);
            self.goes(latch);
        }
    }

    /// Goes to the end of a block or round a loop again.
    fn leave(&mut self, label: Label, values: &[Value]) {
        let mut around = self.flow.around.iter().rev();
        let Some(around) = around.find(|around| around.label == label).cloned() else {
            return;
        };
        self.carry(&around.carried, values);
        self.cross_off(around.ahead, Truth::ALWAYS);
        self.jump(around.goal);
    }

    /// Gives every jump its block.
    pub(super) fn settle(&mut self) {
        let block_of = |mark: Mark| self.flow.marks[mark as usize].unwrap_or(0);
        for &(from, mark) in &self.flow.ways {
            self.program.follow(from, block_of(mark));
        }
        for step in self.program.blocks.iter_mut().flat_map(|b| &mut b.steps) {
            if let Step::Own(own) = step
                && let Some(goal) = &mut own.goal
            {
                *goal = block_of(*goal);
            }
        }
    }

    /// Ends the program, whose last results are `results`.
    pub(super) fn end(&mut self, results: &[super::instruction::Operand]) {
        self.push(NvidiaInstruction::new(Opcode::End, None, results));
    }
}
