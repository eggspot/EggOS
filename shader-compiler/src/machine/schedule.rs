//! Reorders each block so that what takes long starts early and what waits for it comes late,
//! without holding more registers at once than there are.

use super::liveness::{Bits, liveness};
use super::{File, Instruction, Place, Program, Register, Role, Step};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// What an instruction must stay in order with, a bit for each kind of memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Order {
    pub reads: u8,
    pub writes: u8,
}

impl Order {
    /// Nothing moves past it.
    pub(crate) const FENCE: Self = Self {
        reads: u8::MAX,
        writes: u8::MAX,
    };

    const fn meets(self, later: Self) -> bool {
        self.writes & (later.reads | later.writes) != 0 || self.reads & later.writes != 0
    }
}

/// What the scheduler asks about a GPU.
pub(crate) trait Timing<I> {
    /// How long after it starts its results can be used, in instructions.
    fn latency(&self, instruction: &I) -> u32;

    fn order(&self, instruction: &I) -> Order;

    /// Whether it ends the block and so stays last.
    fn is_jump(&self, instruction: &I) -> bool;
}

/// Part of a register that a dependency is about.
type Unit = (u8, Place);

fn units(register: Register) -> impl Iterator<Item = Unit> {
    (0..register.size).map(move |unit| (register.file, register.part(unit, 1).place))
}

#[derive(Default)]
struct Node {
    /// Later steps and how long after this one each may start.
    after: Vec<(usize, u32)>,
    waits_for: usize,
    /// The longest way from its start to the end of the block.
    height: u32,
    ready: u32,
}

fn link(nodes: &mut [Node], from: usize, to: usize, delay: u32) {
    if let Some(link) = nodes[from].after.iter_mut().find(|link| link.0 == to) {
        link.1 = link.1.max(delay);
        return;
    }
    nodes[from].after.push((to, delay));
    nodes[to].waits_for += 1;
}

fn graph<I: Instruction>(steps: &[Step<I>], timing: &impl Timing<I>) -> Vec<Node> {
    let latency = |step: &Step<I>| match step {
        Step::Own(own) => timing.latency(own),
        Step::Moves(_) => 1,
    };
    let order = |step: &Step<I>| match step {
        Step::Own(own) => timing.order(own),
        Step::Moves(_) => Order::default(),
    };
    let mut nodes: Vec<Node> = steps.iter().map(|_| Node::default()).collect();
    let mut writers: BTreeMap<Unit, usize> = BTreeMap::new();
    let mut readers: BTreeMap<Unit, Vec<usize>> = BTreeMap::new();
    let mut ordered: Vec<(usize, Order)> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let mut reads = Vec::new();
        let mut writes = Vec::new();
        step.registers(&mut |register, role| {
            if role != Role::Define && role != Role::EarlyDefine {
                reads.extend(units(register));
            }
            if role != Role::Use && role != Role::LateUse {
                writes.extend(units(register));
            }
        });
        for unit in &reads {
            if let Some(&writer) = writers.get(unit) {
                link(&mut nodes, writer, index, latency(&steps[writer]));
            }
        }
        for unit in &writes {
            for reader in readers.remove(unit).into_iter().flatten() {
                if reader != index {
                    link(&mut nodes, reader, index, 0);
                }
            }
            if let Some(writer) = writers.insert(*unit, index)
                && writer != index
            {
                link(&mut nodes, writer, index, 1);
            }
        }
        for unit in reads {
            readers.entry(unit).or_default().push(index);
        }
        let own = order(step);
        if own != Order::default() {
            for &(earlier, other) in &ordered {
                if other.meets(own) {
                    link(&mut nodes, earlier, index, 1);
                }
            }
            ordered.push((index, own));
        }
    }
    for index in (0..nodes.len()).rev() {
        let longest = nodes[index]
            .after
            .iter()
            .map(|&(to, delay)| nodes[to].height + delay)
            .fold(0, u32::max);
        nodes[index].height = longest.max(latency(&steps[index]));
    }
    nodes
}

/// How many registers a block holds as its steps are put in order.
struct Pressure<'a> {
    files: &'a [File],
    held: Vec<i32>,
    /// Steps of the block that still read each virtual register.
    readers: BTreeMap<u32, u32>,
    leaving: &'a Bits,
    is_held: BTreeMap<u32, bool>,
}

impl Pressure<'_> {
    /// The virtual registers `step` reads and writes, each once.
    fn virtuals<I: Instruction>(step: &Step<I>) -> (Vec<u32>, Vec<u32>) {
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        step.registers(&mut |register, role| {
            let Place::Virtual { number, .. } = register.place else {
                return;
            };
            let is_read = role != Role::Define && role != Role::EarlyDefine;
            let list = match is_read {
                true => &mut reads,
                false => &mut writes,
            };
            if !list.contains(&number) {
                list.push(number);
            }
        });
        (reads, writes)
    }

    fn is_crowded(&self) -> bool {
        self.held
            .iter()
            .zip(self.files)
            .any(|(&held, file)| held * 5 > i32::from(file.units) * 4)
    }

    /// How many more units would be held after `step`, all files together.
    fn change<I: Instruction>(&self, step: &Step<I>, sizes: &[super::Virtual]) -> i32 {
        let (reads, writes) = Self::virtuals(step);
        let mut change = 0;
        for number in writes {
            if !self.is_held.get(&number).copied().unwrap_or(false) {
                change += i32::from(sizes[number as usize].size);
            }
        }
        for number in reads {
            if self.readers.get(&number) == Some(&1) && !self.leaving.has(number) {
                change -= i32::from(sizes[number as usize].size);
            }
        }
        change
    }

    fn run<I: Instruction>(&mut self, step: &Step<I>, sizes: &[super::Virtual]) {
        let (reads, writes) = Self::virtuals(step);
        for number in reads {
            let left = self.readers.entry(number).or_insert(1);
            *left = left.saturating_sub(1);
            if *left == 0 && !self.leaving.has(number) {
                self.set(number, false, sizes);
            }
        }
        for number in writes {
            let is_needed =
                self.readers.get(&number).is_some_and(|&left| left > 0) || self.leaving.has(number);
            self.set(number, is_needed, sizes);
        }
    }

    fn set(&mut self, number: u32, is_held: bool, sizes: &[super::Virtual]) {
        let was_held = self.is_held.insert(number, is_held).unwrap_or(false);
        let register = sizes[number as usize];
        let size = i32::from(register.size);
        let held = &mut self.held[usize::from(register.file)];
        match (was_held, is_held) {
            (false, true) => *held += size,
            (true, false) => *held -= size,
            _ => {}
        }
    }
}

/// Reorders the steps inside each block of `program`.
pub(crate) fn schedule<I: Instruction>(
    program: &mut Program<I>,
    files: &[File],
    timing: &impl Timing<I>,
) {
    let live = liveness(program, files);
    for index in 0..program.blocks.len() {
        let mut leaving = Bits::default();
        let block = &program.blocks[index];
        for &next in block.next.iter().chain(&block.beside) {
            let entering = &live.entering[next as usize];
            match leaving == Bits::default() {
                true => leaving = entering.clone(),
                false => {
                    for number in entering.iter() {
                        leaving.insert(number);
                    }
                }
            }
        }
        let steps = core::mem::take(&mut program.blocks[index].steps);
        let entering = &live.entering[index];
        let ordered = order_block(steps, &program.virtuals, files, timing, entering, &leaving);
        program.blocks[index].steps = ordered;
    }
}

fn order_block<I: Instruction>(
    mut steps: Vec<Step<I>>,
    virtuals: &[super::Virtual],
    files: &[File],
    timing: &impl Timing<I>,
    entering: &Bits,
    leaving: &Bits,
) -> Vec<Step<I>> {
    let jumps = steps
        .iter()
        .rev()
        .take_while(|step| matches!(step, Step::Own(own) if timing.is_jump(own)))
        .count();
    let mut last = steps.split_off(steps.len() - jumps);
    let mut nodes = graph(&steps, timing);
    let mut pressure = Pressure {
        files,
        held: alloc::vec![0; files.len()],
        readers: BTreeMap::new(),
        leaving,
        is_held: BTreeMap::new(),
    };
    for step in steps.iter().chain(&last) {
        for number in Pressure::virtuals(step).0 {
            *pressure.readers.entry(number).or_insert(0) += 1;
        }
    }
    for number in entering.iter() {
        pressure.set(number, true, virtuals);
    }
    let mut ready: Vec<usize> = (0..nodes.len())
        .filter(|&index| nodes[index].waits_for == 0)
        .collect();
    let mut steps: Vec<Option<Step<I>>> = steps.into_iter().map(Some).collect();
    let mut ordered = Vec::with_capacity(steps.len() + jumps);
    let mut now = 0;
    while !ready.is_empty() {
        let is_crowded = pressure.is_crowded();
        let best = ready
            .iter()
            .enumerate()
            .min_by_key(|&(_, &index)| {
                let node = &nodes[index];
                let change = steps[index]
                    .as_ref()
                    .map_or(0, |step| pressure.change(step, virtuals));
                let wait = node.ready.saturating_sub(now);
                let height = u32::MAX - node.height;
                match is_crowded {
                    true => (change, wait, height, index),
                    false => (0, wait, height, index),
                }
            })
            .map_or(0, |(place, _)| place);
        let index = ready.swap_remove(best);
        now = now.max(nodes[index].ready) + 1;
        for (to, delay) in core::mem::take(&mut nodes[index].after) {
            nodes[to].ready = nodes[to].ready.max(now + delay.saturating_sub(1));
            nodes[to].waits_for -= 1;
            if nodes[to].waits_for == 0 {
                ready.push(to);
            }
        }
        if let Some(step) = steps[index].take() {
            pressure.run(&step, virtuals);
            ordered.push(step);
        }
    }
    ordered.append(&mut last);
    ordered
}
