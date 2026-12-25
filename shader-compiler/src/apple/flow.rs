//! Branches and loops. All lanes go through the same code, and each has a count of the levels it
//! waits for: a level in adds one to those that wait, a level out takes one away, and a lane
//! runs where it is zero. A lane that leaves a block waits for as many levels as it goes out.

use super::instruction::{
    AppleInstruction, NESTING, Opcode, Operand, Question, Relation, SAMPLE_BIT, SHUFFLED_LANE,
    table,
};
use super::select::{Held, Selector};
use crate::ir::{Kind, Label, Operation, Region, Results, Value};
use crate::machine::turns::{LastTurn, branches_to, is_empty, last_turn};
use crate::machine::{Program, Register, Step};
use alloc::vec::Vec;

/// A place of the program, before the block it starts is known.
pub(super) type Mark = u32;

const NEVER_ASKED: [Operand; 2] = [Operand::ZERO; 2];
/// What all running lanes answer with yes.
const ALWAYS: Question = Question::is(Relation::FloatEqual);

/// Something lanes branch to the end of, or round again.
#[derive(Debug, Clone)]
struct Around {
    label: Label,
    /// Where a branch to the label goes.
    goal: Mark,
    /// Where what a branch brings goes.
    carried: Vec<Register>,
    /// How many levels in its lanes run.
    level: u8,
}

/// The program's marks and ways between them so far.
#[derive(Debug, Default)]
pub(super) struct Flow {
    marks: Vec<Option<u32>>,
    /// From a block to a mark.
    ways: Vec<(u32, Mark)>,
    around: Vec<Around>,
    depth: u8,
    /// How many levels in the code is.
    level: u8,
}

fn has_flow(region: &Region) -> bool {
    region.operations.iter().any(|operation| {
        matches!(
            operation.kind,
            Kind::If { .. } | Kind::Block { .. } | Kind::Loop { .. }
        )
    })
}

/// Whether lanes ask for what others have, which each must have zero for that waits.
fn has_exchanges(region: &Region) -> bool {
    let mut found = false;
    region.for_each(&mut |operation| {
        found |= matches!(operation.kind, Kind::Subgroup { .. });
    });
    found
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

    /// Starts the block at `mark`, which the code before runs into.
    fn begin(&mut self, mark: Mark) {
        let before = self.program.current();
        let block = self.program.begin(self.flow.depth);
        self.flow.marks[mark as usize] = Some(block);
        self.program.pass(before, block);
    }

    /// Goes on at a new block.
    fn go_on(&mut self) {
        let next = self.mark_ahead();
        self.goes(next);
        self.begin(next);
    }

    fn plain(&mut self, opcode: Opcode) {
        self.push(AppleInstruction::new(opcode, None, &[]));
    }

    /// Has only the lanes for which `question` is answered with yes run on, a level in, and
    /// goes to `other` where there are none.
    pub(super) fn enter(&mut self, (question, operands): (Question, [Operand; 2]), other: Mark) {
        let own = AppleInstruction::new(Opcode::If(question), None, &operands);
        self.emit(own);
        self.flow.level += 1;
        self.push(AppleInstruction::jump(Opcode::JumpWhenNone, other));
        self.goes(other);
        self.go_on();
    }

    /// A level in for all lanes that run.
    fn enter_all(&mut self) {
        let own = AppleInstruction::new(Opcode::If(ALWAYS), None, &NEVER_ASKED);
        self.push(own);
        self.flow.level += 1;
        self.go_on();
    }

    /// Starts the block at `mark` a level out, where the lanes that waited for it run again.
    pub(super) fn leave_level(&mut self, mark: Mark) {
        self.flow.level -= 1;
        self.begin(mark);
        self.plain(Opcode::Pop(1));
    }

    /// Has the running lanes wait until so many levels out.
    fn wait_out(&mut self, levels: u8) {
        let set = AppleInstruction::new(Opcode::SetNesting(levels), Some(NESTING), &[]);
        self.push(set);
        self.plain(Opcode::Pop(0));
    }

    /// Starts what lanes go round, a level in, and gives back where.
    pub(super) fn start_round(&mut self) -> Mark {
        self.enter_all();
        let head = self.mark_ahead();
        self.goes(head);
        self.flow.depth += 1;
        self.begin(head);
        head
    }

    /// Has the lanes for which `question` is answered with yes go round again, and ends what is
    /// gone round.
    pub(super) fn finish_round(
        &mut self,
        (question, operands): (Question, [Operand; 2]),
        head: Mark,
    ) {
        self.emit(AppleInstruction::new(
            Opcode::While(question),
            None,
            &operands,
        ));
        self.go_round(head);
    }

    /// Goes back to `head` where any lane runs, and on a level out where none does.
    fn go_round(&mut self, head: Mark) {
        self.push(AppleInstruction::jump(Opcode::JumpWhenAny, head));
        self.goes(head);
        let end = self.mark_ahead();
        self.goes(end);
        self.flow.depth -= 1;
        self.leave_level(end);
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

    /// The whole shader, once or for one sample after another.
    pub(super) fn body(&mut self) {
        let shader = self.shader;
        if has_exchanges(&shader.body) {
            let clear = AppleInstruction::new(Opcode::MoveImmediate, Some(SHUFFLED_LANE), &[]);
            self.push(clear);
        }
        if has_flow(&shader.body) || self.is_by_sample {
            let set = AppleInstruction::new(Opcode::SetNesting(0), Some(NESTING), &[]);
            self.push(set);
            self.go_on();
        }
        if !self.is_by_sample {
            self.region(&shader.body, &[]);
            return;
        }
        let bit = Operand::of(SAMPLE_BIT);
        let first = AppleInstruction::new(Opcode::MoveImmediate, Some(SAMPLE_BIT), &[]);
        self.push(first.with(1));
        let head = self.start_round();
        self.region(&shader.body, &[]);
        let next = Opcode::Add(1);
        self.push(AppleInstruction::new(
            next,
            Some(SAMPLE_BIT),
            &[Operand::ZERO, bit],
        ));
        let end = Operand::word(1 << self.options.samples);
        let is_left = Question::is(Relation::Below);
        self.finish_round((is_left, [bit, end]), head);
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
        let (question, operands) = self.ask(condition);
        let (first, second, question) = match is_empty(then) {
            true => (otherwise, then, question.inverted()),
            false => (then, otherwise, question),
        };
        let has_other = !is_empty(second);
        let end = self.mark_ahead();
        let other = if has_other { self.mark_ahead() } else { end };
        self.enter((question, operands), other);
        if self.region(first, to) {
            self.goes(end);
        }
        if has_other {
            self.begin(other);
            self.plain(Opcode::Else);
            self.go_on();
            if self.region(second, to) {
                self.goes(end);
            }
        }
        self.leave_level(end);
    }

    fn block(&mut self, to: &[Register], label: Label, body: &Region) {
        if branches_to(label, body) == 0 {
            self.region(body, to);
            return;
        }
        let end = self.mark_ahead();
        self.enter_all();
        self.flow.around.push(Around {
            label,
            goal: end,
            carried: to.to_vec(),
            level: self.flow.level,
        });
        if self.region(body, to) {
            self.goes(end);
        }
        self.flow.around.pop();
        self.leave_level(end);
    }

    fn repeat(
        &mut self,
        to: &[Register],
        label: Label,
        (initial, parameters): (&[Value], Results),
        body: &Region,
    ) {
        let carriers = self.carriers(parameters);
        self.carry(&carriers, initial);
        let head = self.start_round();
        let known = self.known_loads();
        let turn = last_turn(label, body);
        let is_simple = turn.is_some() && branches_to(label, body) == 1;
        match turn.filter(|turn| is_simple && turn.rest.is_empty()) {
            Some(turn) => self.turn_or_leave(&turn, to, &carriers, head),
            None => self.turn_by_level(to, (label, carriers), body, head),
        }
        self.forget_loads(known);
    }

    /// The body of a loop whose last operation asks who goes round again.
    fn turn_or_leave(
        &mut self,
        turn: &LastTurn<'_>,
        to: &[Register],
        carriers: &[Register],
        head: Mark,
    ) {
        self.operations(turn.first, &[]);
        let (question, operands) = self.ask(turn.condition);
        let question = match turn.goes_round_when {
            true => question,
            false => question.inverted(),
        };
        let operands = operands.map(|operand| {
            let written = [to, carriers].concat();
            self.apart_from(operand, &written)
        });
        self.carry(to, &turn.results);
        self.carry(carriers, turn.again);
        self.finish_round((question, operands), head);
    }

    /// The same operand where writing `registers` leaves it as it is.
    fn apart_from(&mut self, operand: Operand, registers: &[Register]) -> Operand {
        use crate::machine::Place;
        let number_of = |register: Register| match register.place {
            Place::Virtual { number, .. } => Some(number),
            Place::Fixed(_) => None,
        };
        let own = operand.register().and_then(number_of);
        let is_written = |&register: &Register| number_of(register) == own;
        if own.is_none() || !registers.iter().any(is_written) {
            return operand;
        }
        let whole = Operand {
            from: operand.from,
            ..Operand::ZERO
        };
        let copy = self.compute(Opcode::Logic(table::FIRST), &[whole, Operand::ZERO]);
        Operand {
            from: copy.from,
            ..operand
        }
    }

    /// The body of any other loop, where lanes that go round again wait for a level within it
    /// and those that leave for one more.
    fn turn_by_level(
        &mut self,
        to: &[Register],
        (label, carriers): (Label, Vec<Register>),
        body: &Region,
        head: Mark,
    ) {
        const BOTH_LEVELS: u8 = 2;
        let (latch, end) = (self.mark_ahead(), self.mark_ahead());
        self.enter_all();
        self.flow.around.push(Around {
            label,
            goal: latch,
            carried: carriers,
            level: self.flow.level,
        });
        if self.operations(&body.operations, to) {
            self.wait_out(BOTH_LEVELS);
            self.goes(end);
        }
        self.flow.around.pop();
        self.leave_level(latch);
        self.push(AppleInstruction::jump(Opcode::JumpWhenAny, head));
        self.goes(head);
        self.flow.depth -= 1;
        self.leave_level(end);
    }

    /// Waits for the end of a block or for a loop's next round.
    fn leave(&mut self, label: Label, values: &[Value]) {
        let mut around = self.flow.around.iter().rev();
        let Some(around) = around.find(|around| around.label == label).cloned() else {
            return;
        };
        self.carry(&around.carried, values);
        self.wait_out(self.flow.level - around.level + 1);
        self.goes(around.goal);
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
}

/// Leaves out the jumps over so little that running it with no lane takes no longer.
pub(super) fn drop_short_jumps(program: &mut Program<AppleInstruction>) {
    const SHORT: usize = 6;
    let lengths: Vec<usize> = program
        .blocks
        .iter()
        .map(|block| block.steps.len())
        .collect();
    let is_short = |from: usize, goal: u32| {
        let passed = &lengths[from + 1..goal as usize];
        passed.iter().sum::<usize>() <= SHORT
    };
    for (index, block) in program.blocks.iter_mut().enumerate() {
        block.steps.retain(|step| {
            !matches!(step, Step::Own(own)
                if own.opcode == Opcode::JumpWhenNone
                    && own.goal.is_some_and(|goal| is_short(index, goal)))
        });
    }
}
