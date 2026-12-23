//! Branches and loops, where lanes that run together go different ways.
//!
//! Lanes that go one way run while the others wait, turned off. A place where lanes meet again
//! has a register with the lanes to turn on there; a lane that leaves for somewhere further
//! out is taken off the lists of all the places it passes by.

use super::instruction::{AmdInstruction, Details, Operand, SCALAR};
use super::opcodes::Opcode;
use super::select::{Held, Selector, units};
use crate::ir::{Kind, Label, Operation, Region, Results, Value};
use crate::machine::{Register, Step};
use alloc::vec::Vec;

/// A place of the program, before the block it starts is known.
pub(super) type Mark = u32;

/// Something lanes come out of together.
#[derive(Debug, Clone)]
struct Around {
    /// None for one side of a branch.
    label: Option<Label>,
    /// The lanes to turn on at the end, where they go different ways inside.
    saved: Option<Register>,
    /// Where lanes that are done with it wait for the others.
    tail: Mark,
    /// A loop's start.
    head: Option<Mark>,
    /// The lanes that go round a loop again.
    again: Option<Register>,
    /// Where what a branch to it brings goes.
    carried: Vec<Register>,
    /// Whether lanes left it for somewhere further out.
    is_left: bool,
}

/// The program's marks and ways between them so far.
#[derive(Debug, Default)]
pub(super) struct Flow {
    marks: Vec<Option<u32>>,
    /// From a block to a mark, and whether only the machine itself goes there.
    ways: Vec<(u32, Mark, bool)>,
    around: Vec<Around>,
    depth: u8,
    /// Where fragments go when none of them counts any more.
    early_end: Option<Mark>,
}

impl Flow {
    /// Whether every lane comes by here at most once.
    pub(super) fn is_straight(&self) -> bool {
        self.around
            .iter()
            .all(|around| around.label.is_some() && around.head.is_none())
    }

    pub(super) const fn early_end(&self) -> Option<Mark> {
        self.early_end
    }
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

    /// Has the machine go on at `mark` without the lanes that run now.
    fn runs(&mut self, mark: Mark) {
        let from = self.program.current();
        self.flow.ways.push((from, mark, true));
    }

    pub(super) fn begin(&mut self, mark: Mark) {
        let block = self.program.begin(self.flow.depth);
        self.flow.marks[mark as usize] = Some(block);
    }

    /// Starts a block after a jump that isn't always taken.
    fn go_on(&mut self) {
        let mark = self.mark_ahead();
        self.goes(mark);
        self.begin(mark);
    }

    pub(super) fn jump(&mut self, opcode: Opcode, mark: Mark) {
        self.push(AmdInstruction::jump(opcode, mark));
    }

    /// Leaves a wave with no lanes left to its next place where there are some.
    fn skip_when_empty(&mut self) {
        let next = self
            .flow
            .around
            .iter()
            .rev()
            .find(|around| around.saved.is_some())
            .map(|around| around.tail);
        if let Some(tail) = next {
            self.jump(Opcode::SCbranchExecz, tail);
            self.runs(tail);
            self.go_on();
        }
    }

    /// Goes on with the lanes whose quad still has a fragment that counts.
    pub(super) fn drop_finished_quads(&mut self, live: Register) {
        let size = self.mask_units();
        let needed = match self.is_whole_quad {
            true => {
                let whole = self.by_lanes(Opcode::SWqmB32, Opcode::SWqmB64);
                self.scalar(whole, size, &[live.into()])
            }
            false => live,
        };
        let and = self.by_lanes(Opcode::SAndB32, Opcode::SAndB64);
        let exec = self.exec();
        self.push(AmdInstruction::new(
            and,
            Some(exec),
            &[exec.into(), needed.into()],
        ));
        if self.flow.around.iter().any(|around| around.saved.is_some()) {
            self.skip_when_empty();
            return;
        }
        let end = match self.flow.early_end {
            Some(end) => end,
            None => self.mark_ahead(),
        };
        self.flow.early_end = Some(end);
        self.jump(Opcode::SCbranchExecz, end);
        self.goes(end);
        self.go_on();
    }

    /// Runs `body` once for each different set of `values`, with the lanes that have it, and
    /// hands it their registers for all lanes.
    pub(super) fn for_each_alike(
        &mut self,
        values: &[Value],
        body: impl FnOnce(&mut Self, &[Register]),
    ) {
        let exec = self.exec();
        let size = self.mask_units();
        let saved = self.saved(exec);
        let vectors: Vec<Register> = values
            .iter()
            .map(|&value| self.read_vector(value))
            .collect();
        let head = self.mark_ahead();
        self.goes(head);
        self.flow.depth += 1;
        self.begin(head);
        let mut alike: Option<Register> = None;
        let mut shared = Vec::with_capacity(vectors.len());
        for vector in vectors {
            let first = self.first_lane(vector.into());
            for unit in 0..vector.size {
                let operands = [first.part(unit, 1).into(), vector.part(unit, 1).into()];
                let same = self.compare(Opcode::VCmpEqU32, &operands, Details::NONE);
                alike = Some(match alike {
                    None => same,
                    Some(before) => {
                        let and = self.by_lanes(Opcode::SAndB32, Opcode::SAndB64);
                        self.scalar(and, size, &[before.into(), same.into()])
                    }
                });
            }
            shared.push(first);
        }
        let alike = match alike {
            Some(alike) => alike,
            None => self.saved(exec),
        };
        let save = self.by_lanes(Opcode::SAndSaveexecB32, Opcode::SAndSaveexecB64);
        let all = self.scalar(save, size, &[alike.into()]);
        body(self, &shared);
        let xor = self.by_lanes(Opcode::SXorB32, Opcode::SXorB64);
        self.push(AmdInstruction::new(
            xor,
            Some(exec),
            &[exec.into(), all.into()],
        ));
        self.jump(Opcode::SCbranchExecnz, head);
        self.runs(head);
        self.flow.depth -= 1;
        self.go_on();
        self.set_exec(saved.into());
    }

    /// New registers for what a branch, a block or a loop carries.
    fn carriers(&mut self, values: Results) -> Vec<Register> {
        values
            .iter()
            .map(|value| {
                let size = units(self.width(value));
                if self.is_scalar[value.index()] {
                    let register = self.scalar_register(size);
                    self.hold(value, Held::Scalar(register));
                    register
                } else {
                    let register = self.vector_register(size);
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
            for (unit, &word) in (0..).zip(words) {
                let word = match to.file == SCALAR && word.is_vector() {
                    true => self.first_lane(word).into(),
                    false => word,
                };
                moves.push(self.move_word(to.part(unit, 1), word));
            }
        }
        self.moves(moves);
    }

    /// Writes `region`, whose results go to `to`, and says whether lanes come out at its end.
    fn region(&mut self, region: &Region, to: &[Register]) -> bool {
        let known = self.loaded.len();
        let mut comes_out = true;
        for operation in &region.operations {
            match &operation.kind {
                Kind::Yield(values) => self.carry(to, values),
                Kind::Branch { label, values } => {
                    self.leave(*label, values);
                    comes_out = false;
                }
                Kind::Return | Kind::Unreachable => {}
                _ => self.operation(operation),
            }
        }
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
            } => match self.divergence.differs(*condition) {
                true => self.part(&to, *condition, then, otherwise),
                false => self.choose(&to, *condition, then, otherwise),
            },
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

    /// A branch all lanes take the same way.
    fn choose(&mut self, to: &[Register], condition: Value, then: &Region, otherwise: &Region) {
        let has_other = !is_empty(otherwise);
        let other = self.mark_ahead();
        let end = self.mark_ahead();
        let target = if has_other { other } else { end };
        self.condition(condition);
        self.jump(Opcode::SCbranchScc0, target);
        self.goes(target);
        self.go_on();
        if self.region(then, to) {
            if has_other {
                self.jump(Opcode::SBranch, end);
            }
            self.goes(end);
        }
        if has_other {
            self.begin(other);
            if self.region(otherwise, to) {
                self.goes(end);
            }
        }
        self.begin(end);
    }

    /// A branch lanes take different ways.
    fn part(&mut self, to: &[Register], condition: Value, then: &Region, otherwise: &Region) {
        let has_other = !is_empty(otherwise);
        let other = self.mark_ahead();
        let end = self.mark_ahead();
        let size = self.mask_units();
        let mask = self.mask(condition);
        let save = self.by_lanes(Opcode::SAndSaveexecB32, Opcode::SAndSaveexecB64);
        let saved = self.scalar(save, size, &[mask.into()]);
        let mut tail = if has_other { other } else { end };
        self.flow.around.push(Around {
            label: None,
            saved: Some(saved),
            tail,
            head: None,
            again: None,
            carried: Vec::new(),
            is_left: false,
        });
        self.goes(tail);
        if !is_cheap(then) {
            self.jump(Opcode::SCbranchExecz, tail);
        }
        self.go_on();
        if self.region(then, to) {
            self.goes(end);
        }
        self.runs(tail);
        if has_other {
            self.begin(other);
            tail = end;
            if let Some(around) = self.flow.around.last_mut() {
                around.tail = end;
            }
            let and_not = self.by_lanes(Opcode::SAndn2B32, Opcode::SAndn2B64);
            let exec = self.exec();
            self.push(AmdInstruction::new(
                and_not,
                Some(exec),
                &[saved.into(), mask.into()],
            ));
            if !is_cheap(otherwise) {
                self.jump(Opcode::SCbranchExecz, tail);
                self.runs(tail);
                self.go_on();
            }
            if self.region(otherwise, to) {
                self.goes(end);
            }
            self.runs(tail);
        }
        self.meet(end);
    }

    /// Ends the innermost thing lanes went apart in, at `end`.
    fn meet(&mut self, end: Mark) {
        self.begin(end);
        let Some(around) = self.flow.around.pop() else {
            return;
        };
        if let Some(saved) = around.saved {
            self.set_exec(saved.into());
        }
        if around.is_left {
            self.skip_when_empty();
        }
    }

    fn block(&mut self, to: &[Register], label: Label, body: &Region) {
        let end = self.mark_ahead();
        let exec = self.exec();
        let saved = match self.divergence.parts(label) {
            true => Some(self.saved(exec)),
            false => None,
        };
        self.flow.around.push(Around {
            label: Some(label),
            saved,
            tail: end,
            head: None,
            again: None,
            carried: to.to_vec(),
            is_left: false,
        });
        if self.region(body, to) {
            self.goes(end);
        }
        if saved.is_some() {
            self.runs(end);
        }
        self.meet(end);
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
        let head = self.mark_ahead();
        let end = self.mark_ahead();
        let carriers = self.carriers(parameters);
        self.carry(&carriers, initial);
        if !is_parted {
            self.goes(head);
            self.flow.depth += 1;
            self.begin(head);
            self.flow.around.push(Around {
                label: Some(label),
                saved: None,
                tail: end,
                head: Some(head),
                again: None,
                carried: carriers,
                is_left: false,
            });
            if self.region(body, to) {
                self.goes(end);
            }
            self.flow.depth -= 1;
            self.meet(end);
            return;
        }
        let latch = self.mark_ahead();
        let exec = self.exec();
        let saved = self.saved(exec);
        let again = self.mask_register();
        let clear = self.by_lanes(Opcode::SMovB32, Opcode::SMovB64);
        let none = AmdInstruction::new(clear, Some(again), &[Operand::small(0)]);
        self.push(none.clone());
        let next: Vec<Register> = carriers
            .iter()
            .map(|register| match register.file {
                SCALAR => self.scalar_register(register.size),
                _ => *register,
            })
            .collect();
        self.goes(head);
        self.flow.depth += 1;
        self.begin(head);
        self.flow.around.push(Around {
            label: Some(label),
            saved: Some(saved),
            tail: latch,
            head: Some(head),
            again: Some(again),
            carried: next.clone(),
            is_left: false,
        });
        if self.region(body, to) {
            self.goes(end);
        }
        self.runs(latch);
        self.begin(latch);
        self.set_exec(again.into());
        self.push(none);
        let mut moves = Vec::new();
        for (&to, &from) in carriers.iter().zip(&next) {
            if to.file == SCALAR {
                for unit in 0..to.size {
                    moves.push(self.move_word(to.part(unit, 1), from.part(unit, 1).into()));
                }
            }
        }
        self.moves(moves);
        self.jump(Opcode::SCbranchExecnz, head);
        self.runs(head);
        self.runs(end);
        self.flow.depth -= 1;
        self.meet(end);
    }

    /// Goes to the end of a block or round a loop again.
    fn leave(&mut self, label: Label, values: &[Value]) {
        let Some(place) = self
            .flow
            .around
            .iter()
            .rposition(|around| around.label == Some(label))
        else {
            return;
        };
        let target = self.flow.around[place].clone();
        self.carry(&target.carried, values);
        let goal = target.head.unwrap_or(target.tail);
        if !self.divergence.parts(label) {
            self.jump(Opcode::SBranch, goal);
            self.goes(goal);
            return;
        }
        let exec = self.exec();
        let and_not = self.by_lanes(Opcode::SAndn2B32, Opcode::SAndn2B64);
        let mut stop = target.tail;
        for inner in place + 1..self.flow.around.len() {
            let around = &mut self.flow.around[inner];
            let Some(saved) = around.saved else {
                continue;
            };
            around.is_left = true;
            stop = around.tail;
            self.push(AmdInstruction::new(
                and_not,
                Some(saved),
                &[saved.into(), exec.into()],
            ));
        }
        if let Some(again) = target.again {
            let or = self.by_lanes(Opcode::SOrB32, Opcode::SOrB64);
            self.push(AmdInstruction::new(
                or,
                Some(again),
                &[again.into(), exec.into()],
            ));
        }
        self.goes(goal);
        self.jump(Opcode::SBranch, stop);
        self.runs(stop);
    }

    /// Gives every jump its block, and drops those to the next one.
    pub(super) fn settle(&mut self) {
        let block_of = |mark: Mark| self.flow.marks[mark as usize].unwrap_or(0);
        for &(from, mark, is_beside) in &self.flow.ways {
            match is_beside {
                true => self.program.pass(from, block_of(mark)),
                false => self.program.follow(from, block_of(mark)),
            }
        }
        let mut next_filled = crate::ir::number(self.program.blocks.len());
        for number in (0..crate::ir::number(self.program.blocks.len())).rev() {
            let block = &mut self.program.blocks[number as usize];
            if let Some(Step::Own(own)) = block.steps.last_mut()
                && let Some(mark) = own.details.target
            {
                let target = block_of(mark);
                own.details.target = Some(target);
                if target > number && target <= next_filled {
                    block.steps.pop();
                }
            }
            if !block.steps.is_empty() {
                next_filled = number;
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

/// Whether running a region with no lanes costs less than a jump over it.
fn is_cheap(region: &Region) -> bool {
    const MOST: usize = 5;
    region.operations.len() <= MOST
        && region.operations.iter().all(|operation| {
            matches!(
                operation.kind,
                Kind::Alu { .. } | Kind::Constant(_) | Kind::Undefined | Kind::Yield(_)
            )
        })
}
