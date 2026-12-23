//! Branches and loops, with the hardware's own instructions for lanes that go different ways.
//!
//! The hardware remembers for each lane where it goes on, and turns it on again there. It
//! knows branches and loops only, so a block that lanes leave early is a loop that goes round
//! once. A lane that leaves several loops at once notes where it goes, leaves the innermost,
//! and is sent further out after each of them.

use super::instruction::{Across, IntelInstruction, Operand, Predicate, SCALAR, Type};
use super::opcodes::{Condition, Opcode};
use super::select::{Held, Selector, words_of};
use crate::ir::{Kind, Label, Operation, Region, Results, Value};
use crate::machine::{Register, Step};
use alloc::vec::Vec;

/// A place of the program, before the block it starts is known.
pub(super) type Mark = u32;

/// A loop of the hardware's.
#[derive(Debug, Clone)]
struct Round {
    label: Label,
    /// Whether lanes that branch to the label go round again; otherwise they leave.
    is_loop: bool,
    /// The instruction that goes round.
    turn: Mark,
    end: Mark,
    /// Where what a branch to it brings goes.
    carried: Vec<Register>,
    /// In each lane whether it is on its way here out of an inner loop.
    is_coming: Option<Register>,
}

/// Something lanes come out of together.
#[derive(Debug, Clone)]
struct Around {
    /// None for one side of a branch.
    round: Option<Round>,
    /// Where the thread goes on when no lane is left inside.
    tail: Mark,
    /// Whether lanes go different ways inside.
    is_parted: bool,
    /// Whether lanes left it for somewhere further out.
    is_left: bool,
}

/// The program's marks and ways between them so far.
#[derive(Debug, Default)]
pub(super) struct Flow {
    marks: Vec<Option<u32>>,
    /// From a block to a mark, and whether only the thread itself goes there.
    ways: Vec<(u32, Mark, bool)>,
    around: Vec<Around>,
    depth: u8,
    /// Where fragments go when none of their quad counts any more.
    early_end: Option<Mark>,
}

/// The labels branched to in `region`.
fn labels_in(region: &Region, labels: &mut Vec<Label>) {
    region.for_each(&mut |operation| {
        if let Kind::Branch { label, .. } = &operation.kind
            && !labels.contains(label)
        {
            labels.push(*label);
        }
    });
}

/// How a loop's body ends, where its last branch decides whether to go round again.
struct Turning<'a> {
    condition: Value,
    /// Whether the lanes for which the condition holds go on.
    goes_on_when: bool,
    before: &'a [Operation],
    /// What the lanes that go on do before they go round.
    rest: &'a [Operation],
    again: &'a [Value],
    /// What the loop gives the lanes that leave.
    results: Vec<Value>,
}

fn turning(label: Label, body: &Region) -> Option<Turning<'_>> {
    let (last, given): (usize, &[Value]) = match body.operations.last().map(|last| &last.kind) {
        Some(Kind::Yield(values)) => (body.operations.len().checked_sub(2)?, values),
        Some(_) => (body.operations.len() - 1, &[]),
        None => return None,
    };
    let Operation {
        results,
        kind: Kind::If {
            condition,
            then,
            otherwise,
        },
    } = &body.operations[last]
    else {
        return None;
    };
    let goes_on_when = [(true, then, otherwise), (false, otherwise, then)]
        .into_iter()
        .find_map(|(when, inner, outer)| {
            let Some(Kind::Branch { label: to, values }) =
                inner.operations.last().map(|last| &last.kind)
            else {
                return None;
            };
            let left: &[Value] = match &outer.operations[..] {
                [] => &[],
                [only] => match &only.kind {
                    Kind::Yield(values) => values,
                    _ => return None,
                },
                _ => return None,
            };
            (*to == label).then_some((when, inner, values, left))
        });
    let (goes_on_when, inner, again, left) = goes_on_when?;
    let results = given
        .iter()
        .map(|&value| {
            let place = results.iter().position(|result| result == value);
            place.map_or(value, |place| left[place])
        })
        .collect();
    Some(Turning {
        condition: *condition,
        goes_on_when,
        before: &body.operations[..last],
        rest: &inner.operations[..inner.operations.len() - 1],
        again,
        results,
    })
}

impl Selector<'_> {
    pub(super) fn mark_ahead(&mut self) -> Mark {
        self.flow.marks.push(None);
        crate::ir::number(self.flow.marks.len()) - 1
    }

    /// Has the lanes that run now go on at `mark`.
    pub(super) fn goes(&mut self, mark: Mark) {
        let from = self.program.current();
        self.flow.ways.push((from, mark, false));
    }

    /// Has the thread go on at `mark` without the lanes that run now.
    fn runs(&mut self, mark: Mark) {
        let from = self.program.current();
        self.flow.ways.push((from, mark, true));
    }

    pub(super) fn begin(&mut self, mark: Mark) {
        let block = self.program.begin(self.flow.depth);
        self.flow.marks[mark as usize] = Some(block);
        self.first_running = None;
    }

    /// Starts a block after a jump that isn't always taken.
    fn go_on(&mut self) {
        let mark = self.mark_ahead();
        self.goes(mark);
        self.begin(mark);
    }

    fn jump(&mut self, opcode: Opcode, near: Mark, far: Mark, predicate: Option<Predicate>) {
        let own = IntelInstruction::jump(opcode, self.lanes(), near, far);
        self.push(match predicate {
            Some(predicate) => own.with(predicate),
            None => own,
        });
    }

    /// Where the thread goes on when no lane is left here.
    fn next_tail(&self) -> Option<Mark> {
        self.flow.around.last().map(|around| around.tail)
    }

    fn is_in_parted(&self) -> bool {
        self.flow.around.iter().any(|around| around.is_parted)
    }

    /// Has the thread go on where lanes wait, unless all went the same way.
    fn runs_on(&mut self) {
        if self.is_in_parted()
            && let Some(tail) = self.next_tail()
        {
            self.runs(tail);
        }
    }

    /// Writes the end of a branch as a block of its own, at `end`.
    fn meet(&mut self, end: Mark, is_left: bool) {
        self.begin(end);
        let after = self.mark_ahead();
        let near = self.next_tail().or(self.flow.early_end).unwrap_or(after);
        self.jump(Opcode::Endif, near, near, None);
        if is_left {
            self.runs_on();
        }
        self.goes(after);
        self.begin(after);
    }

    /// Writes the instruction that goes round, at `turn`.
    fn turn(&mut self, turn: Mark, head: Mark, end: Mark, (is_loop, is_parted): (bool, bool)) {
        self.begin(turn);
        self.jump(Opcode::While, head, head, None);
        if is_loop {
            self.goes(head);
        }
        if is_parted {
            self.runs(end);
        }
    }

    /// Stops the fragments whose quad no longer counts.
    pub(super) fn drop_finished_quads(&mut self, live: Register) {
        let end = match self.flow.early_end {
            Some(end) => end,
            None => self.mark_ahead(),
        };
        self.flow.early_end = Some(end);
        let predicate = Predicate {
            is_inverted: true,
            across: Across::AnyOfQuad,
            ..Predicate::on(live)
        };
        let near = self.next_tail().unwrap_or(end);
        self.jump(Opcode::Halt, near, end, Some(predicate));
        self.goes(end);
        self.runs_on();
        for around in &mut self.flow.around {
            around.is_left = true;
        }
        self.go_on();
    }

    /// Brings back the fragments that stopped early.
    pub(super) fn gather_stopped(&mut self) {
        let Some(end) = self.flow.early_end.take() else {
            return;
        };
        let last = self.mark_ahead();
        self.goes(last);
        self.begin(last);
        self.jump(Opcode::Halt, end, end, None);
        self.goes(end);
        self.begin(end);
    }

    /// Runs `body` once for each different set of `values`, with the lanes that have it, and
    /// hands it their registers for all lanes.
    pub(super) fn for_each_alike(
        &mut self,
        values: &[Value],
        body: impl FnOnce(&mut Self, &[Register]),
    ) {
        let own: Vec<Register> = values
            .iter()
            .map(|&value| self.read_vector(value))
            .collect();
        let known = (self.loaded.len(), self.constants.len());
        let [head, meeting, turn, end] = core::array::from_fn(|_| self.mark_ahead());
        self.goes(head);
        self.flow.depth += 1;
        self.begin(head);
        let mut alike: Option<Register> = None;
        let mut shared = Vec::with_capacity(own.len());
        for register in own {
            let first = self.first_lane(register);
            for word in 0..self.word_count(register) {
                let operands =
                    [register, first].map(|of| Operand::of(self.word_of(of, word), Type::U32));
                let same = self.compare(Condition::Equal, &operands);
                alike = Some(match alike {
                    None => same,
                    Some(before) => {
                        let flags = [before, same].map(super::glue::flag_bits);
                        self.combine(Opcode::And, &flags)
                    }
                });
            }
            shared.push(first);
        }
        let alike = match alike {
            Some(alike) => alike,
            None => self.running(),
        };
        self.jump(Opcode::If, meeting, meeting, Some(Predicate::on(alike)));
        self.goes(meeting);
        self.go_on();
        body(self, &shared);
        self.goes(meeting);
        self.begin(meeting);
        let after = self.mark_ahead();
        self.jump(Opcode::Endif, after, after, None);
        self.goes(after);
        self.begin(after);
        self.jump(Opcode::Break, turn, turn, Some(Predicate::on(alike)));
        self.goes(end);
        self.goes(turn);
        self.turn(turn, head, end, (true, true));
        self.flow.depth -= 1;
        self.begin(end);
        self.loaded.truncate(known.0);
        self.constants.truncate(known.1);
    }

    /// New registers for what a branch, a block or a loop carries.
    fn carriers(&mut self, values: Results) -> Vec<Register> {
        values
            .iter()
            .map(|value| {
                let words = words_of(self.width(value));
                if self.is_scalar[value.index()] {
                    let register = self.scalar_register(words);
                    self.hold(value, Held::Scalar(register));
                    register
                } else {
                    let register = self.vector_register(words);
                    self.hold(value, Held::Vector(register));
                    register
                }
            })
            .collect()
    }

    fn carry(&mut self, to: &[Register], values: &[Value]) {
        let words: Vec<Vec<Operand>> = values.iter().map(|&value| self.words(value)).collect();
        let mut moves = Vec::with_capacity(to.len());
        for (&to, words) in to.iter().zip(&words) {
            for (word, &from) in (0..).zip(words) {
                let to = self.word_of(to, word);
                self.move_word(&mut moves, to, from);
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
        let known = (self.loaded.len(), self.constants.len());
        let comes_out = self.operations(&region.operations, to);
        self.loaded.truncate(known.0);
        self.constants.truncate(known.1);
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
            } => self.repeat(&to, *label, initial, *parameters, body),
            _ => {}
        }
    }

    fn branch(&mut self, to: &[Register], condition: Value, then: &Region, otherwise: &Region) {
        let is_parted = self.divergence.differs(condition);
        let mask = self.mask(condition);
        let (first, second, predicate) = match is_empty(then) {
            true => (otherwise, then, Predicate::off(mask)),
            false => (then, otherwise, Predicate::on(mask)),
        };
        let has_other = !is_empty(second);
        let end = self.mark_ahead();
        let turned = self.mark_ahead();
        let other = self.mark_ahead();
        let away = if has_other { other } else { end };
        self.jump(Opcode::If, away, end, Some(predicate));
        self.goes(away);
        self.go_on();
        self.flow.around.push(Around {
            round: None,
            tail: if has_other { turned } else { end },
            is_parted,
            is_left: false,
        });
        if self.region(first, to) {
            self.goes(if has_other { turned } else { end });
        }
        if has_other {
            self.begin(turned);
            self.jump(Opcode::Else, end, end, None);
            self.goes(end);
            if self.is_in_parted() {
                self.runs(other);
            }
            if let Some(around) = self.flow.around.last_mut() {
                around.tail = end;
            }
            self.begin(other);
            if self.region(second, to) {
                self.goes(end);
            }
        }
        let is_left = self.flow.around.pop().is_some_and(|around| around.is_left);
        self.meet(end, is_left);
    }

    /// The labels further out that lanes in `region` leave for, once `own` is ended.
    fn left_for(&self, own: Label, region: &Region) -> Vec<Label> {
        let mut labels = Vec::new();
        labels_in(region, &mut labels);
        labels.retain(|&label| {
            label != own
                && self.flow.around.iter().any(|around| {
                    around
                        .round
                        .as_ref()
                        .is_some_and(|round| round.label == label)
                })
        });
        labels
    }

    /// A register for the lanes that come to `label` out of the loops in `body`, where some do.
    fn coming(&mut self, label: Label, body: &Region) -> Option<Register> {
        let mut is_crossed = false;
        body.for_each(&mut |operation| {
            let inner = match &operation.kind {
                Kind::Loop { body, .. } => body,
                Kind::Block { label, body } => {
                    let mut labels = Vec::new();
                    labels_in(body, &mut labels);
                    if !labels.contains(label) {
                        return;
                    }
                    body
                }
                _ => return,
            };
            let mut labels = Vec::new();
            labels_in(inner, &mut labels);
            is_crossed |= labels.contains(&label);
        });
        is_crossed.then(|| self.vector_register(1))
    }

    fn clear(&mut self, is_coming: Option<Register>) {
        if let Some(register) = is_coming {
            self.fill(register, &[Operand::ZERO]);
        }
    }

    /// Sends the lanes that only passed through the loop just ended further out.
    fn pass_on(&mut self, labels: &[Label]) {
        for &label in labels {
            let Some(round) = self.round(label) else {
                continue;
            };
            let Some(is_coming) = round.is_coming else {
                continue;
            };
            let operands = [Operand::of(is_coming, Type::U32), Operand::ZERO];
            let mask = self.compare(Condition::NotEqual, &operands);
            self.leave_round(label, Some(Predicate::on(mask)));
            self.go_on();
        }
    }

    fn round(&self, label: Label) -> Option<Round> {
        self.flow
            .around
            .iter()
            .filter_map(|around| around.round.as_ref())
            .find(|round| round.label == label)
            .cloned()
    }

    fn block(&mut self, to: &[Register], label: Label, body: &Region) {
        let mut labels = Vec::new();
        labels_in(body, &mut labels);
        if !labels.contains(&label) {
            self.region(body, to);
            return;
        }
        let is_parted = self.divergence.parts(label);
        let further = self.left_for(label, body);
        let [head, turn, end] = core::array::from_fn(|_| self.mark_ahead());
        let is_coming = self.coming(label, body);
        self.clear(is_coming);
        self.goes(head);
        self.begin(head);
        self.flow.around.push(Around {
            round: Some(Round {
                label,
                is_loop: false,
                turn,
                end,
                carried: to.to_vec(),
                is_coming,
            }),
            tail: turn,
            is_parted,
            is_left: false,
        });
        if self.region(body, to) {
            self.leave_round(label, None);
        }
        self.flow.around.pop();
        let is_beside = is_parted || self.is_in_parted();
        self.turn(turn, head, end, (false, is_beside));
        self.begin(end);
        self.pass_on(&further);
    }

    fn repeat(
        &mut self,
        to: &[Register],
        label: Label,
        initial: &[Value],
        parameters: Results,
        body: &Region,
    ) {
        let is_parted = self.divergence.parts(label);
        let further = self.left_for(label, body);
        let [head, latch, turn, end] = core::array::from_fn(|_| self.mark_ahead());
        let carriers = self.carriers(parameters);
        self.carry(&carriers, initial);
        let next: Vec<Register> = carriers
            .iter()
            .map(|register| match register.file {
                SCALAR if is_parted => self.scalar_register(register.size),
                _ => *register,
            })
            .collect();
        let is_coming = self.coming(label, body);
        self.goes(head);
        self.flow.depth += 1;
        self.begin(head);
        self.clear(is_coming);
        self.flow.around.push(Around {
            round: Some(Round {
                label,
                is_loop: true,
                turn,
                end,
                carried: next.clone(),
                is_coming,
            }),
            tail: latch,
            is_parted,
            is_left: false,
        });
        let known = (self.loaded.len(), self.constants.len());
        match turning(label, body) {
            Some(turning) => self.turn_or_leave(&turning, to, &next, latch),
            None => {
                if self.operations(&body.operations, to) {
                    self.jump(Opcode::Break, latch, turn, None);
                    self.goes(end);
                    self.runs(latch);
                }
            }
        }
        self.loaded.truncate(known.0);
        self.constants.truncate(known.1);
        self.begin(latch);
        let mut moves = Vec::new();
        for (&to, &from) in carriers.iter().zip(&next) {
            if to != from {
                for word in 0..to.size {
                    let from = Operand::of(from.part(word, 1), Type::U32);
                    self.move_word(&mut moves, to.part(word, 1), from);
                }
            }
        }
        self.moves(moves);
        self.goes(turn);
        self.flow.around.pop();
        let is_beside = is_parted || self.is_in_parted();
        self.turn(turn, head, end, (true, is_beside));
        self.flow.depth -= 1;
        self.begin(end);
        self.pass_on(&further);
    }

    /// The body of a loop whose last branch leaves it or goes round again.
    fn turn_or_leave(
        &mut self,
        turning: &Turning<'_>,
        to: &[Register],
        next: &[Register],
        latch: Mark,
    ) {
        if !self.operations(turning.before, &[]) {
            return;
        }
        let mask = self.mask(turning.condition);
        self.carry(to, &turning.results);
        let leaves = match turning.goes_on_when {
            true => Predicate::off(mask),
            false => Predicate::on(mask),
        };
        let Some(Round { turn, end, .. }) = self
            .flow
            .around
            .last()
            .and_then(|around| around.round.clone())
        else {
            return;
        };
        self.jump(Opcode::Break, latch, turn, Some(leaves));
        self.goes(end);
        self.runs_on();
        self.go_on();
        if self.operations(turning.rest, &[]) {
            self.carry(next, turning.again);
            self.goes(latch);
        }
    }

    /// Goes to the end of a block or round a loop again.
    fn leave(&mut self, label: Label, values: &[Value]) {
        let Some(round) = self.round(label) else {
            return;
        };
        self.carry(&round.carried, values);
        self.leave_round(label, None);
    }

    /// Takes the lanes that run, or some of them, to where a branch to `label` goes, or out of
    /// the innermost loop on their way there.
    fn leave_round(&mut self, label: Label, predicate: Option<Predicate>) {
        let is_round = |around: &Around| around.round.is_some();
        let Some(innermost) = self.flow.around.iter().rposition(is_round) else {
            return;
        };
        let Some(inner) = self.flow.around[innermost].round.clone() else {
            return;
        };
        let is_there = inner.label == label;
        if !is_there
            && predicate.is_none()
            && let Some(is_coming) = self.round(label).and_then(|round| round.is_coming)
        {
            self.fill(is_coming, &[Operand::word(1)]);
        }
        let near = self.next_tail().unwrap_or(inner.turn);
        let goes_round = is_there && inner.is_loop;
        let opcode = match goes_round {
            true => Opcode::Continue,
            false => Opcode::Break,
        };
        let goal = match goes_round {
            true => self.flow.around[innermost].tail,
            false => inner.end,
        };
        self.jump(opcode, near, inner.turn, predicate);
        self.goes(goal);
        if near != goal {
            self.runs(near);
        }
        for around in &mut self.flow.around[innermost + 1..] {
            around.is_left = true;
        }
    }

    /// Gives every jump its blocks.
    pub(super) fn settle(&mut self) {
        let block_of = |mark: Mark| self.flow.marks[mark as usize].unwrap_or(0);
        for &(from, mark, is_beside) in &self.flow.ways {
            match is_beside {
                true => self.program.pass(from, block_of(mark)),
                false => self.program.follow(from, block_of(mark)),
            }
        }
        for block in &mut self.program.blocks {
            if let Some(Step::Own(own)) = block.steps.last_mut()
                && let Some(jump) = &mut own.jump
            {
                jump.near = block_of(jump.near);
                jump.far = block_of(jump.far);
            }
        }
    }
}

/// Whether a region does nothing and gives nothing.
fn is_empty(region: &Region) -> bool {
    region
        .operations
        .iter()
        .all(|operation| matches!(&operation.kind, Kind::Yield(values) if values.is_empty()))
}
