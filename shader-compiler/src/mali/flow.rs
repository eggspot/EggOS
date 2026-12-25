//! Branches and loops. Lanes that went different ways meet again where the last instruction
//! before a place several ways lead to says so, those at the lowest place running first.

use super::instruction::{MaliInstruction, Opcode, Operand};
use super::select::{Held, Selector};
use crate::ir::{Kind, Label, Operation, Region, Results, Value};
use crate::machine::turns::{LastTurn, branches_to, is_empty, last_turn};
use crate::machine::{Place, Register, Step};
use alloc::vec::Vec;

/// A place of the program, before the block it starts is known.
pub(super) type Mark = u32;

/// Something lanes branch to the end of, or round again.
#[derive(Debug, Clone)]
struct Around {
    label: Label,
    /// Where a branch to the label goes.
    goal: Mark,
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
}

impl Selector<'_> {
    pub(super) fn mark_ahead(&mut self) -> Mark {
        self.flow.marks.push(None);
        crate::ir::number(self.flow.marks.len()) - 1
    }

    /// Notes that lanes come from here to `mark`.
    fn goes(&mut self, mark: Mark) {
        let from = self.program.current();
        self.flow.ways.push((from, mark));
    }

    /// Starts the block at `mark`, which lanes come to by a jump only.
    pub(super) fn begin(&mut self, mark: Mark) {
        let block = self.program.begin(self.flow.depth);
        self.flow.marks[mark as usize] = Some(block);
    }

    /// Goes on at `mark`, where others jump to.
    pub(super) fn arrive(&mut self, mark: Mark) {
        self.goes(mark);
        self.begin(mark);
    }

    /// Starts what lanes go round, and gives back where.
    pub(super) fn start_round(&mut self) -> Mark {
        let head = self.mark_ahead();
        self.goes(head);
        self.flow.depth += 1;
        self.begin(head);
        head
    }

    /// Has the lanes that are here all go round again, and ends what is gone round.
    pub(super) fn finish_round(&mut self, head: Mark) {
        self.jump(head);
        self.flow.depth -= 1;
    }

    pub(super) fn jump(&mut self, mark: Mark) {
        self.push(MaliInstruction::jump(Opcode::Jump, mark, &[]));
        self.goes(mark);
    }

    /// Has the lanes for which `word` is zero, or isn't, go to `mark`, and the others on here.
    pub(super) fn part(&mut self, word: Operand, when_zero: bool, mark: Mark) {
        self.leap(word, when_zero, mark);
        let next = self.mark_ahead();
        self.arrive(next);
    }

    fn leap(&mut self, word: Operand, when_zero: bool, mark: Mark) {
        let opcode = Opcode::JumpWhere {
            is_inverted: when_zero,
        };
        self.emit(MaliInstruction::jump(opcode, mark, &[word]));
        self.goes(mark);
    }

    /// Has the lanes for which `value` is `when` go to `mark`, and the others on here.
    fn part_by(&mut self, value: Value, when: bool, mark: Mark) {
        let (word, is_contrary) = self.ask(value);
        self.part(word, is_contrary == when, mark);
    }

    /// The same word where writing `registers` leaves it as it is.
    fn apart_from(&mut self, word: Operand, registers: &[Register]) -> Operand {
        let number_of = |register: Register| match register.place {
            Place::Virtual { number, .. } => Some(number),
            Place::Fixed(_) => None,
        };
        let own = word.register().and_then(number_of);
        let is_written = |&register: &Register| number_of(register) == own;
        match own.is_some() && registers.iter().any(is_written) {
            true => self.compute(Opcode::Move, &[word]),
            false => word,
        }
    }

    /// New registers for what a branch, a block or a loop carries.
    fn carriers(&mut self, values: Results) -> Vec<Register> {
        values
            .iter()
            .map(|value| {
                let register = self.register_for(self.width(value));
                self.hold(value, Held::Vector(register));
                register
            })
            .collect()
    }

    fn carry(&mut self, to: &[Register], values: &[Value]) {
        let words: Vec<Vec<Operand>> = values.iter().map(|&value| self.words(value)).collect();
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
        let known = self.known_loads();
        let comes_out = self.operations(&region.operations, to);
        self.forget_loads(known);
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
        let (first, second, skips_when) = match is_empty(then) {
            true => (otherwise, then, true),
            false => (then, otherwise, false),
        };
        let has_other = !is_empty(second);
        let end = self.mark_ahead();
        let other = if has_other { self.mark_ahead() } else { end };
        self.part_by(condition, skips_when, other);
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
        self.begin(end);
    }

    fn block(&mut self, to: &[Register], label: Label, body: &Region) {
        if branches_to(label, body) == 0 {
            self.region(body, to);
            return;
        }
        let end = self.mark_ahead();
        self.flow.around.push(Around {
            label,
            goal: end,
            carried: to.to_vec(),
        });
        if self.region(body, to) {
            self.goes(end);
        }
        self.flow.around.pop();
        self.begin(end);
    }

    fn repeat(
        &mut self,
        to: &[Register],
        label: Label,
        (initial, parameters): (&[Value], Results),
        body: &Region,
    ) {
        let last_turn = last_turn(label, body);
        let turns = branches_to(label, body);
        let has_latch = turns > usize::from(last_turn.is_some());
        let [head, end] = core::array::from_fn(|_| self.mark_ahead());
        let latch = if has_latch { self.mark_ahead() } else { head };
        let carriers = self.carriers(parameters);
        self.carry(&carriers, initial);
        self.goes(head);
        self.flow.depth += 1;
        self.begin(head);
        self.flow.around.push(Around {
            label,
            goal: latch,
            carried: carriers.clone(),
        });
        let known = self.known_loads();
        match last_turn {
            Some(turn) => self.turn_or_leave(&turn, to, &carriers, (latch, end), has_latch),
            None => {
                if self.operations(&body.operations, to) {
                    self.jump(end);
                }
            }
        }
        self.forget_loads(known);
        self.flow.around.pop();
        if has_latch {
            self.begin(latch);
            self.jump(head);
        }
        self.flow.depth -= 1;
        self.begin(end);
    }

    /// The body of a loop whose last branch leaves it or goes round again.
    fn turn_or_leave(
        &mut self,
        turn: &LastTurn<'_>,
        to: &[Register],
        carriers: &[Register],
        (latch, end): (Mark, Mark),
        has_latch: bool,
    ) {
        if !self.operations(turn.first, &[]) {
            return;
        }
        if turn.rest.is_empty() && !has_latch {
            let (word, is_contrary) = self.ask(turn.condition);
            let word = self.apart_from(word, to);
            let word = self.apart_from(word, carriers);
            self.carry(to, &turn.results);
            self.carry(carriers, turn.again);
            self.leap(word, is_contrary == turn.goes_round_when, latch);
            self.goes(end);
            return;
        }
        self.carry(to, &turn.results);
        self.part_by(turn.condition, !turn.goes_round_when, end);
        if self.operations(turn.rest, &[]) {
            self.carry(carriers, turn.again);
            match has_latch {
                true => self.goes(latch),
                false => self.jump(latch),
            }
        }
    }

    /// Goes to the end of a block or round a loop again.
    fn leave(&mut self, label: Label, values: &[Value]) {
        let mut around = self.flow.around.iter().rev();
        let Some(around) = around.find(|around| around.label == label).cloned() else {
            return;
        };
        self.carry(&around.carried, values);
        self.jump(around.goal);
    }

    /// Gives every jump its block, and leaves out those to the next one.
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
        for (next, block) in (1..).zip(&mut self.program.blocks) {
            let is_to_next = matches!(block.steps.last(), Some(Step::Own(own))
                if own.opcode == Opcode::Jump && own.goal == Some(next));
            if is_to_next {
                block.steps.pop();
            }
        }
    }
}
