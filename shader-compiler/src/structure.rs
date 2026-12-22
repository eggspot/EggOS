//! Makes the tree of [`crate::ir`] from a graph of basic blocks, for the languages with jumps:
//! SPIR-V and DXIL. A block several others jump to follows a [`crate::ir::Kind::Block`] around
//! them, a loop's exits follow the loop, and everything else nests where it is jumped to. The
//! method is Norman Ramsey's ("Beyond Relooper", 2022), except that code after a loop never
//! ends up inside it: lanes that leave early would run it a turn at a time.

use crate::builder::Builder;
use crate::ir::{Alu, Kind, Label, Value};
use alloc::vec::Vec;

/// How a basic block ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    Goto(usize),
    Branch {
        condition: Value,
        yes: usize,
        no: usize,
    },
    /// Goes to the block beside the equal number, each there once, or to the default.
    Switch {
        value: Value,
        cases: Vec<(u64, usize)>,
        default: usize,
    },
    /// Leaves an open block of the builder's: the end of a function written where it is called.
    Leave(Label),
    Return,
    Unreachable,
}

/// The blocks of a function, as its language has them.
pub trait Blocks {
    /// Writes block `block`'s operations, and says how it ends.
    fn write(&mut self, builder: &mut Builder, block: usize) -> Exit;
    /// Writes what the jump from `from` to `to` does: handing values to `to`'s phis.
    fn jump(&mut self, builder: &mut Builder, from: usize, to: usize);
}

/// The graph jumps into the middle of a loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Irreducible;

const NONE: usize = usize::MAX;

/// The order, dominators and loops of a graph; blocks are named by their place in `order`.
struct Shape {
    /// The reachable blocks, each before the ones it jumps forward to.
    order: Vec<usize>,
    /// The place in `order` of each of the graph's blocks.
    place: Vec<usize>,
    dominator: Vec<usize>,
    loops: Vec<Loop>,
    is_header: Vec<bool>,
    /// The blocks written after a block's own end, in order.
    after_block: Vec<Vec<usize>>,
    /// The blocks written after the loop a header starts, in order.
    after_loop: Vec<Vec<usize>>,
}

struct Loop {
    header: usize,
    contains: Vec<bool>,
}

fn reverse_postorder(successors: &[Vec<usize>]) -> Vec<usize> {
    let mut order = Vec::with_capacity(successors.len());
    let mut is_seen = alloc::vec![false; successors.len()];
    let mut open: Vec<(usize, usize)> = alloc::vec![(0, 0)];
    is_seen[0] = true;
    while let Some((block, next)) = open.last_mut() {
        let block = *block;
        let count = successors[block].len();
        if *next == count {
            order.push(block);
            open.pop();
            continue;
        }
        let successor = successors[block][count - 1 - *next];
        *next += 1;
        if !core::mem::replace(&mut is_seen[successor], true) {
            open.push((successor, 0));
        }
    }
    order.reverse();
    order
}

fn dominators(predecessors: &[Vec<usize>]) -> Vec<usize> {
    let mut dominator = alloc::vec![NONE; predecessors.len()];
    dominator[0] = 0;
    let common = |dominator: &[usize], mut a: usize, mut b: usize| {
        while a != b {
            while a > b {
                a = dominator[a];
            }
            while b > a {
                b = dominator[b];
            }
        }
        a
    };
    loop {
        let mut is_changed = false;
        for block in 1..predecessors.len() {
            let new = predecessors[block]
                .iter()
                .copied()
                .filter(|&from| dominator[from] != NONE)
                .reduce(|a, b| common(&dominator, a, b))
                .unwrap_or(0);
            is_changed |= core::mem::replace(&mut dominator[block], new) != new;
        }
        if !is_changed {
            return dominator;
        }
    }
}

impl Shape {
    fn new(successors: &[Vec<usize>]) -> Result<Self, Irreducible> {
        let order = reverse_postorder(successors);
        let count = order.len();
        let mut place = alloc::vec![NONE; successors.len()];
        for (index, &block) in order.iter().enumerate() {
            place[block] = index;
        }
        let mut predecessors: Vec<Vec<usize>> = alloc::vec![Vec::new(); count];
        for (from, &block) in order.iter().enumerate() {
            for &to in &successors[block] {
                let to = place[to];
                if !predecessors[to].contains(&from) {
                    predecessors[to].push(from);
                }
            }
        }
        let mut shape = Self {
            dominator: dominators(&predecessors),
            order,
            place,
            loops: Vec::new(),
            is_header: alloc::vec![false; count],
            after_block: alloc::vec![Vec::new(); count],
            after_loop: alloc::vec![Vec::new(); count],
        };
        shape.find_loops(&predecessors)?;
        shape.find_places(&predecessors);
        Ok(shape)
    }

    fn dominates(&self, a: usize, mut b: usize) -> bool {
        while b > a {
            b = self.dominator[b];
        }
        a == b
    }

    fn find_loops(&mut self, predecessors: &[Vec<usize>]) -> Result<(), Irreducible> {
        for header in 0..predecessors.len() {
            let mut waiting: Vec<usize> = predecessors[header]
                .iter()
                .copied()
                .filter(|&from| from >= header)
                .collect();
            if waiting.is_empty() {
                continue;
            }
            let mut contains = alloc::vec![false; predecessors.len()];
            contains[header] = true;
            while let Some(block) = waiting.pop() {
                if !self.dominates(header, block) {
                    return Err(Irreducible);
                }
                if !core::mem::replace(&mut contains[block], true) {
                    waiting.extend(&predecessors[block]);
                }
            }
            self.is_header[header] = true;
            self.loops.push(Loop { header, contains });
        }
        Ok(())
    }

    /// Decides which blocks can't nest where they are jumped to, and what they follow instead.
    fn find_places(&mut self, predecessors: &[Vec<usize>]) {
        for block in 1..predecessors.len() {
            let dominator = self.dominator[block];
            let left = self
                .loops
                .iter()
                .find(|around| around.contains[dominator] && !around.contains[block])
                .map(|around| around.header);
            let forward = predecessors[block].iter().filter(|&&from| from < block);
            if let Some(header) = left {
                self.after_loop[header].push(block);
            } else if forward.count() > 1 {
                self.after_block[dominator].push(block);
            }
        }
    }
}

struct Writer<'a, B> {
    shape: &'a Shape,
    blocks: &'a mut B,
    /// Where a jump to each block goes while the block or loop for it is open.
    labels: Vec<Option<Label>>,
}

/// Writes the graph whose block `n` jumps to `successors[n]`, starting with block 0, to
/// `builder`; the region open there has ended afterwards.
///
/// Values one block defines and another uses may end up in regions that don't see each other:
/// [`crate::passes::repair_scopes`] is to follow.
///
/// # Errors
/// When a loop has more than one way in.
pub fn structure<B: Blocks>(
    successors: &[Vec<usize>],
    builder: &mut Builder,
    blocks: &mut B,
) -> Result<(), Irreducible> {
    let shape = Shape::new(successors)?;
    let mut writer = Writer {
        labels: alloc::vec![None; shape.order.len()],
        shape: &shape,
        blocks,
    };
    writer.chain(builder, 0);
    Ok(())
}

impl<B: Blocks> Writer<'_, B> {
    /// Writes `block` and all that only it leads to.
    fn chain(&mut self, builder: &mut Builder, block: usize) {
        let mut next = Some(block);
        while let Some(block) = next {
            next = match self.shape.is_header[block] {
                true => self.around_loop(builder, block),
                false => self.inside(builder, block),
            };
        }
    }

    /// Opens a block for each of `followers`, so that jumps to it leave the block.
    fn open(&mut self, builder: &mut Builder, followers: &[usize]) {
        for &follower in followers.iter().rev() {
            self.labels[follower] = Some(builder.begin_block());
        }
    }

    /// Closes those blocks and writes each follower after its own; the last is left to the
    /// caller.
    fn close(&mut self, builder: &mut Builder, followers: &[usize]) -> Option<usize> {
        let (&last, others) = followers.split_last()?;
        for &follower in others {
            builder.end();
            self.labels[follower] = None;
            self.chain(builder, follower);
        }
        builder.end();
        self.labels[last] = None;
        Some(last)
    }

    fn around_loop(&mut self, builder: &mut Builder, header: usize) -> Option<usize> {
        let shape = self.shape;
        let followers = &shape.after_loop[header];
        self.open(builder, followers);
        let (label, _) = builder.begin_loop(Vec::new());
        self.labels[header] = Some(label);
        let next = self.inside(builder, header);
        if let Some(next) = next {
            self.chain(builder, next);
        }
        builder.end();
        builder.effect(Kind::Unreachable);
        self.labels[header] = None;
        self.close(builder, followers)
    }

    fn inside(&mut self, builder: &mut Builder, block: usize) -> Option<usize> {
        let shape = self.shape;
        let followers = &shape.after_block[block];
        let exit = self.blocks.write(builder, shape.order[block]);
        self.open(builder, followers);
        let next = match exit {
            Exit::Goto(to) => self.jump(builder, block, to),
            Exit::Branch { yes, no, .. } if yes == no => self.jump(builder, block, yes),
            Exit::Branch { condition, yes, no } => {
                builder.begin_if(condition);
                self.go(builder, block, yes);
                builder.begin_else();
                self.go(builder, block, no);
                builder.end();
                builder.effect(Kind::Unreachable);
                None
            }
            Exit::Switch {
                value,
                cases,
                default,
            } => {
                let mut cases = cases;
                cases.retain(|&(_, to)| to != default);
                self.switch(builder, block, value, &cases);
                self.jump(builder, block, default)
            }
            Exit::Leave(label) => {
                builder.branch(label, Vec::new());
                None
            }
            Exit::Return => {
                builder.effect(Kind::Return);
                None
            }
            Exit::Unreachable => {
                builder.effect(Kind::Unreachable);
                None
            }
        };
        if followers.is_empty() {
            return next;
        }
        if let Some(next) = next {
            self.chain(builder, next);
        }
        self.close(builder, followers)
    }

    fn switch(
        &mut self,
        builder: &mut Builder,
        block: usize,
        value: Value,
        cases: &[(u64, usize)],
    ) {
        let width = builder.width(value);
        for (index, &(_, to)) in cases.iter().enumerate() {
            if cases[..index].iter().any(|&(_, earlier)| earlier == to) {
                continue;
            }
            let mut is_here = None;
            for &(number, _) in cases[index..].iter().filter(|&&(_, target)| target == to) {
                let number = builder.constant(number, width);
                let is_equal = builder.alu(Alu::IEqual, &[value, number]);
                is_here = Some(match is_here {
                    Some(earlier) => builder.alu(Alu::Or, &[earlier, is_equal]),
                    None => is_equal,
                });
            }
            if let Some(is_here) = is_here {
                builder.begin_if(is_here);
                self.go(builder, block, to);
                builder.end();
            }
        }
    }

    /// Writes the jump to `to`, and `to` itself when it nests here.
    fn go(&mut self, builder: &mut Builder, from: usize, to: usize) {
        if let Some(next) = self.jump(builder, from, to) {
            self.chain(builder, next);
        }
    }

    /// Writes the jump to `to`; `to` when it is to be written right here.
    fn jump(&mut self, builder: &mut Builder, from: usize, to: usize) -> Option<usize> {
        self.blocks.jump(builder, self.shape.order[from], to);
        let to = self.shape.place[to];
        match self.labels[to] {
            Some(label) => {
                builder.branch(label, Vec::new());
                None
            }
            None => Some(to),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::check;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::{Local, Shader, Stage, Width};
    use crate::passes::{optimise, repair_scopes};

    /// A program over one register: each block changes it and jumps on.
    struct Program {
        register: Local,
        blocks: Vec<(Step, Next)>,
        jumps: Vec<(usize, usize)>,
    }

    #[derive(Clone, Copy)]
    enum Step {
        Add(u32),
        Double,
    }

    #[derive(Clone)]
    enum Next {
        Goto(usize),
        IfBelow(u32, usize, usize),
        IfOdd(usize, usize),
        Switch(Vec<(u64, usize)>, usize),
        Return,
    }

    impl Blocks for Program {
        fn write(&mut self, builder: &mut Builder, block: usize) -> Exit {
            let zero = builder.integer(0);
            let value = builder.read_local(self.register, zero);
            let (step, next) = self.blocks[block].clone();
            let value = match step {
                Step::Add(amount) => builder.iadd_constant(value, amount),
                Step::Double => builder.iadd(value, value),
            };
            builder.write_local(self.register, zero, value);
            match next {
                Next::Goto(to) => Exit::Goto(to),
                Next::IfBelow(limit, yes, no) => {
                    let limit = builder.integer(limit);
                    let condition = builder.alu(Alu::ULess, &[value, limit]);
                    Exit::Branch { condition, yes, no }
                }
                Next::IfOdd(yes, no) => {
                    let one = builder.integer(1);
                    let low = builder.alu(Alu::And, &[value, one]);
                    let condition = builder.is_nonzero(low);
                    Exit::Branch { condition, yes, no }
                }
                Next::Switch(cases, default) => Exit::Switch {
                    value,
                    cases,
                    default,
                },
                Next::Return => {
                    write_word(builder, 0, value);
                    Exit::Return
                }
            }
        }

        fn jump(&mut self, _builder: &mut Builder, from: usize, to: usize) {
            self.jumps.push((from, to));
        }
    }

    fn successors(blocks: &[(Step, Next)]) -> Vec<Vec<usize>> {
        blocks
            .iter()
            .map(|(_, next)| match next {
                Next::Goto(to) => vec![*to],
                Next::IfBelow(_, yes, no) | Next::IfOdd(yes, no) => vec![*yes, *no],
                Next::Switch(cases, default) => {
                    let mut to: Vec<usize> = cases.iter().map(|&(_, to)| to).collect();
                    to.push(*default);
                    to
                }
                Next::Return => Vec::new(),
            })
            .collect()
    }

    fn run_plainly(blocks: &[(Step, Next)], mut value: u32) -> u32 {
        let mut block = 0;
        loop {
            let (step, next) = &blocks[block];
            value = match step {
                Step::Add(amount) => value.wrapping_add(*amount),
                Step::Double => value.wrapping_mul(2),
            };
            block = match next {
                Next::Goto(to) => *to,
                Next::IfBelow(limit, yes, no) => match value < *limit {
                    true => *yes,
                    false => *no,
                },
                Next::IfOdd(yes, no) => match value & 1 {
                    0 => *no,
                    _ => *yes,
                },
                Next::Switch(cases, default) => cases
                    .iter()
                    .find(|&&(number, _)| number == u64::from(value))
                    .map_or(*default, |&(_, to)| to),
                Next::Return => return value,
            };
        }
    }

    fn same_as_the_graph(blocks: Vec<(Step, Next)>, given: impl IntoIterator<Item = u32>) {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let register = builder.local(Width::W32, 1);
        let zero = builder.integer(0);
        let first = read_word(&mut builder, 0);
        builder.write_local(register, zero, first);
        let graph = successors(&blocks);
        let mut program = Program {
            register,
            blocks,
            jumps: Vec::new(),
        };
        structure(&graph, &mut builder, &mut program).unwrap();
        let mut shader = builder.finish();
        repair_scopes(&mut shader);
        assert_eq!(check(&shader), Ok(()));
        let mut optimised = shader.clone();
        optimise(&mut optimised);
        assert_eq!(check(&optimised), Ok(()));
        for given in given {
            let expected = run_plainly(&program.blocks, given);
            assert_eq!(compute_words(&shader, &[given], 1), [expected]);
            assert_eq!(compute_words(&optimised, &[given], 1), [expected]);
        }
    }

    #[test]
    fn both_sides_of_a_branch_meet_again() {
        same_as_the_graph(
            vec![
                (Step::Add(1), Next::IfOdd(1, 2)),
                (Step::Double, Next::Goto(3)),
                (Step::Add(7), Next::Goto(3)),
                (Step::Add(100), Next::Return),
            ],
            0..4,
        );
    }

    #[test]
    fn a_loop_with_two_ways_out_leaves_each_to_its_own_code() {
        same_as_the_graph(
            vec![
                (Step::Add(0), Next::Goto(1)),
                (Step::Add(3), Next::IfBelow(50, 2, 4)),
                (Step::Double, Next::IfOdd(5, 3)),
                (Step::Add(1), Next::IfBelow(40, 1, 5)),
                (Step::Add(1000), Next::Goto(6)),
                (Step::Add(2000), Next::Goto(6)),
                (Step::Double, Next::Return),
            ],
            [0, 1, 5, 17, 60],
        );
    }

    #[test]
    fn a_loop_in_a_loop_goes_round_as_often_as_the_graph() {
        same_as_the_graph(
            vec![
                (Step::Add(1), Next::Goto(1)),
                (Step::Add(2), Next::Goto(2)),
                (Step::Add(5), Next::IfOdd(2, 3)),
                (Step::Add(1), Next::IfBelow(90, 1, 4)),
                (Step::Double, Next::Return),
            ],
            [0, 3, 8, 200],
        );
    }

    #[test]
    fn a_case_falls_into_the_next() {
        same_as_the_graph(
            vec![
                (
                    Step::Add(0),
                    Next::Switch(vec![(1, 1), (2, 2), (7, 1), (9, 4)], 3),
                ),
                (Step::Add(10), Next::Goto(2)),
                (Step::Add(20), Next::Goto(4)),
                (Step::Add(30), Next::Goto(4)),
                (Step::Double, Next::Return),
            ],
            0..10,
        );
    }

    #[test]
    fn a_jump_into_a_loop_is_refused() {
        let graph = [vec![1, 2], vec![2], vec![1, 3], Vec::new()];
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let register = builder.local(Width::W32, 1);
        let mut program = Program {
            register,
            blocks: Vec::new(),
            jumps: Vec::new(),
        };
        let result = structure(&graph, &mut builder, &mut program);
        assert_eq!(result, Err(Irreducible));
    }
}
