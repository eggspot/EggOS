//! Splits a shader where it sends a ray or calls another one. What runs before and what runs
//! after are segments of their own, and the values that are still needed wait in the shader's
//! frame in between. A loop with such a place in it goes round by way of the frame too, so that
//! no segment is entered in the middle of a loop.

use crate::builder::Builder;
use crate::ir::{Kind, Label, Local, Operation, Region, Results, SystemValue, Value, Width};
use crate::structure::{Blocks, Exit, structure};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// How a block ends.
#[derive(Debug, Clone)]
enum End {
    Goto(usize),
    Branch {
        condition: Value,
        yes: usize,
        no: usize,
    },
    /// Runs other shaders and goes on at a block.
    Suspend(Box<Kind>, usize),
    Return,
    Unreachable,
}

#[derive(Debug, Clone)]
struct Basic {
    operations: Vec<Operation>,
    end: End,
}

/// Where a region hands its values when it ends in one of the ways it can.
#[derive(Debug, Clone)]
struct Target {
    block: usize,
    /// The arrays of one element that its values go to.
    values: Vec<Local>,
}

/// A shader's body as a graph.
#[derive(Debug)]
pub(super) struct Graph {
    blocks: Vec<Basic>,
    /// The first block, where the shader goes on after each call, and the loops around those.
    entries: Vec<usize>,
    /// The arrays that hold something needed at the start of each block.
    live: Vec<Vec<bool>>,
}

/// Whether `region` has a place where other shaders run.
pub(super) fn suspends(region: &Region) -> bool {
    let mut suspends = false;
    region.for_each(&mut |operation| {
        suspends |= matches!(operation.kind, Kind::TraceRay(_) | Kind::CallShader { .. });
    });
    suspends
}

struct Maker<'a> {
    builder: &'a mut Builder,
    blocks: Vec<Basic>,
    entries: Vec<usize>,
    targets: BTreeMap<Label, Target>,
}

impl Maker<'_> {
    fn block(&mut self) -> usize {
        self.blocks.push(Basic {
            operations: Vec::new(),
            end: End::Unreachable,
        });
        self.blocks.len() - 1
    }

    fn define(&mut self, at: usize, kind: Kind, width: Width) -> Value {
        let results = self.builder.shader_mut().define([width]);
        self.blocks[at].operations.push(Operation { results, kind });
        results.first
    }

    fn write(&mut self, at: usize, local: Local, value: Value) {
        let index = self.define(at, Kind::Constant(0), Width::W32);
        let write = Kind::WriteLocal {
            local,
            index,
            value,
        };
        self.blocks[at].operations.push(Operation::effect(write));
    }

    /// Has `results` be what the arrays `from` hold.
    fn read(&mut self, at: usize, results: Results, from: &[Local]) {
        for (value, &local) in results.iter().zip(from) {
            let index = self.define(at, Kind::Constant(0), Width::W32);
            self.blocks[at].operations.push(Operation {
                results: Results {
                    first: value,
                    count: 1,
                },
                kind: Kind::ReadLocal { local, index },
            });
        }
    }

    fn locals_for(&mut self, results: Results) -> Vec<Local> {
        results
            .iter()
            .map(|value| {
                let width = self.builder.width(value);
                self.builder.local(width, 1)
            })
            .collect()
    }

    fn go(&mut self, at: usize, target: &Target, values: &[Value]) {
        for (&local, &value) in target.values.iter().zip(values) {
            self.write(at, local, value);
        }
        self.blocks[at].end = End::Goto(target.block);
    }

    /// Writes `region` from block `at` on; yielding goes to `after`.
    fn region(&mut self, region: Region, mut at: usize, after: Option<&Target>) {
        for Operation { results, kind } in region.operations {
            match kind {
                Kind::If {
                    condition,
                    then,
                    otherwise,
                } => {
                    let end = self.end_of(results);
                    let [yes, no] = [(); 2].map(|()| self.block());
                    self.blocks[at].end = End::Branch { condition, yes, no };
                    self.region(then, yes, Some(&end));
                    self.region(otherwise, no, Some(&end));
                    at = self.after(&end, results);
                }
                Kind::Block { label, body } => {
                    let end = self.end_of(results);
                    self.targets.insert(label, end.clone());
                    self.region(body, at, Some(&end));
                    at = self.after(&end, results);
                }
                Kind::Loop {
                    label,
                    initial,
                    parameters,
                    body,
                } => {
                    let end = self.end_of(results);
                    let start = self.end_of(parameters);
                    self.go(at, &start, &initial);
                    self.targets.insert(label, start.clone());
                    let first = self.after(&start, parameters);
                    self.region(body, first, Some(&end));
                    let suspends = |block: &Basic| matches!(block.end, End::Suspend(..));
                    if self.blocks[first..].iter().any(suspends) {
                        self.entries.push(first);
                    }
                    at = self.after(&end, results);
                }
                Kind::Yield(values) => {
                    match after {
                        Some(after) => self.go(at, after, &values),
                        None => self.blocks[at].end = End::Return,
                    }
                    return;
                }
                Kind::Branch { label, values } => {
                    let target = self.targets[&label].clone();
                    self.go(at, &target, &values);
                    return;
                }
                Kind::Return => {
                    self.blocks[at].end = End::Return;
                    return;
                }
                Kind::Unreachable => return,
                call @ (Kind::TraceRay(_) | Kind::CallShader { .. }) => {
                    let next = self.block();
                    self.entries.push(next);
                    self.blocks[at].end = End::Suspend(Box::new(call), next);
                    at = next;
                }
                kind => self.blocks[at].operations.push(Operation { results, kind }),
            }
        }
    }

    /// A block that takes values for `results`.
    fn end_of(&mut self, results: Results) -> Target {
        Target {
            values: self.locals_for(results),
            block: self.block(),
        }
    }

    fn after(&mut self, target: &Target, results: Results) -> usize {
        self.read(target.block, results, &target.values);
        target.block
    }

    /// Hands every value that another block uses on in an array, or writes it again there.
    fn part(&mut self) {
        let mut home: BTreeMap<Value, (usize, Option<Kind>)> = BTreeMap::new();
        for (number, block) in self.blocks.iter().enumerate() {
            for operation in &block.operations {
                let again = match &operation.kind {
                    kind @ (Kind::Constant(_) | Kind::Undefined) => Some(kind.clone()),
                    Kind::System(value) if !matches!(value, SystemValue::Ray(..)) => {
                        Some(operation.kind.clone())
                    }
                    _ => None,
                };
                for value in operation.results.iter() {
                    home.insert(value, (number, again.clone()));
                }
            }
        }
        let mut carried: BTreeMap<Value, Local> = BTreeMap::new();
        for number in 0..self.blocks.len() {
            let block = &mut self.blocks[number];
            let operations = core::mem::take(&mut block.operations);
            let mut end = core::mem::replace(&mut block.end, End::Unreachable);
            let mut taken: BTreeMap<Value, Value> = BTreeMap::new();
            for mut operation in operations {
                let mut foreign = Vec::new();
                operation.kind.operands(&mut |&value| foreign.push(value));
                self.take(number, &foreign, &home, &mut carried, &mut taken);
                operation.kind.operands_mut(&mut |value| {
                    *value = taken.get(value).copied().unwrap_or(*value);
                });
                self.blocks[number].operations.push(operation);
            }
            let mut foreign = Vec::new();
            end.operands_mut(&mut |value| foreign.push(*value));
            self.take(number, &foreign, &home, &mut carried, &mut taken);
            end.operands_mut(&mut |value| {
                *value = taken.get(value).copied().unwrap_or(*value);
            });
            self.blocks[number].end = end;
        }
        for number in 0..self.blocks.len() {
            let operations = core::mem::take(&mut self.blocks[number].operations);
            for operation in operations {
                let results = operation.results;
                self.blocks[number].operations.push(operation);
                for value in results.iter() {
                    if let Some(&local) = carried.get(&value) {
                        self.write(number, local, value);
                    }
                }
            }
        }
    }

    /// Brings those of `values` that other blocks define into block `number`.
    fn take(
        &mut self,
        number: usize,
        values: &[Value],
        home: &BTreeMap<Value, (usize, Option<Kind>)>,
        carried: &mut BTreeMap<Value, Local>,
        taken: &mut BTreeMap<Value, Value>,
    ) {
        for &value in values {
            let Some((of, again)) = home.get(&value) else {
                continue;
            };
            if *of == number || taken.contains_key(&value) {
                continue;
            }
            let width = self.builder.width(value);
            let own = match again {
                Some(kind) => self.define(number, kind.clone(), width),
                None => {
                    let local = *carried
                        .entry(value)
                        .or_insert_with(|| self.builder.local(width, 1));
                    let index = self.define(number, Kind::Constant(0), Width::W32);
                    self.define(number, Kind::ReadLocal { local, index }, width)
                }
            };
            taken.insert(value, own);
        }
    }
}

impl End {
    fn operands_mut(&mut self, visit: &mut impl FnMut(&mut Value)) {
        match self {
            Self::Branch { condition, .. } => visit(condition),
            Self::Suspend(call, _) => call.operands_mut(visit),
            Self::Goto(_) | Self::Return | Self::Unreachable => {}
        }
    }

    fn successors(&self) -> Vec<usize> {
        match *self {
            Self::Goto(to) | Self::Suspend(_, to) => alloc::vec![to],
            Self::Branch { yes, no, .. } => alloc::vec![yes, no],
            Self::Return | Self::Unreachable => Vec::new(),
        }
    }
}

impl Graph {
    /// The graph of `body`, whose values and labels are the builder's own. The arrays that are
    /// there already for all shaders, the first `shared` ones, never wait in a frame.
    pub(super) fn of(builder: &mut Builder, body: Region, shared: usize) -> Self {
        let mut maker = Maker {
            builder,
            blocks: Vec::new(),
            entries: alloc::vec![0],
            targets: BTreeMap::new(),
        };
        let first = maker.block();
        maker.region(body, first, None);
        maker.part();
        let (blocks, mut entries) = (maker.blocks, maker.entries);
        entries.sort_unstable();
        entries.dedup();
        let live = live_arrays(&blocks, builder, shared);
        Self {
            blocks,
            entries,
            live,
        }
    }

    /// How many segments there are; the first starts the shader.
    pub(super) fn segments(&self) -> usize {
        self.entries.len()
    }

    /// Whether `local` waits in the frame at any time.
    pub(super) fn is_kept(&self, local: usize) -> bool {
        self.entries[1..]
            .iter()
            .any(|&entry| self.live[entry][local])
    }

    /// The arrays needed when segment `segment` starts.
    pub(super) fn needed(&self, segment: usize) -> impl Iterator<Item = Local> {
        let live = &self.live[self.entries[segment]];
        (0..)
            .zip(live)
            .filter(|&(_, &is_live)| is_live)
            .map(|(local, _)| Local(local))
    }
}

/// Which arrays hold something needed where each block starts.
fn live_arrays(blocks: &[Basic], builder: &Builder, shared: usize) -> Vec<Vec<bool>> {
    let locals = &builder.shader().locals;
    let mut needs = alloc::vec![alloc::vec![false; locals.len()]; blocks.len()];
    let mut writes = needs.clone();
    for (block, (needs, writes)) in blocks.iter().zip(needs.iter_mut().zip(&mut writes)) {
        for operation in &block.operations {
            match operation.kind {
                Kind::ReadLocal { local, .. } => {
                    let place = local.0 as usize;
                    needs[place] |= place >= shared && !writes[place];
                }
                Kind::WriteLocal { local, .. } => {
                    let place = local.0 as usize;
                    writes[place] |= locals[place].length == 1;
                }
                _ => {}
            }
        }
    }
    let mut live = needs;
    loop {
        let mut is_changed = false;
        for (number, block) in blocks.iter().enumerate().rev() {
            for after in block.end.successors() {
                for local in shared..locals.len() {
                    let is_needed = live[after][local] && !writes[number][local];
                    if is_needed && !live[number][local] {
                        live[number][local] = true;
                        is_changed = true;
                    }
                }
            }
        }
        if !is_changed {
            return live;
        }
    }
}

/// What the segments of a shader do at their ends.
pub(super) trait Ends {
    /// Leaves for the shaders that `call` runs; segment `next` goes on afterwards.
    fn suspend(&mut self, builder: &mut Builder, call: &Kind, next: usize);
    /// Goes on with segment `next` at once.
    fn go_on(&mut self, builder: &mut Builder, next: usize);
    fn finish(&mut self, builder: &mut Builder);
}

struct Segment<'a, E> {
    graph: &'a Graph,
    /// The graph's numbers of the segment's blocks.
    blocks: Vec<usize>,
    renamed: BTreeMap<Value, Value>,
    end: Label,
    ends: &'a mut E,
}

/// Writes segment `segment` of `graph` to `builder`.
pub(super) fn write_segment(
    builder: &mut Builder,
    graph: &Graph,
    segment: usize,
    ends: &mut impl Ends,
) {
    let mut blocks = alloc::vec![graph.entries[segment]];
    let mut successors: Vec<Vec<usize>> = Vec::new();
    while let Some(&block) = blocks.get(successors.len()) {
        let mut own = Vec::new();
        if !matches!(graph.blocks[block].end, End::Suspend(..)) {
            for after in graph.blocks[block].end.successors() {
                if graph.entries.contains(&after) {
                    continue;
                }
                let known = blocks.iter().position(|&one| one == after);
                own.push(known.unwrap_or_else(|| {
                    blocks.push(after);
                    blocks.len() - 1
                }));
            }
        }
        successors.push(own);
    }
    let end = builder.begin_block();
    let mut segment = Segment {
        graph,
        blocks,
        renamed: BTreeMap::new(),
        end,
        ends,
    };
    structure(&successors, builder, &mut segment)
        .expect("the loops of a segment are those of a tree of regions");
    builder.end();
}

impl<E: Ends> Segment<'_, E> {
    fn place(&self, block: usize) -> usize {
        self.blocks
            .iter()
            .position(|&one| one == block)
            .expect("a segment has the blocks it goes to")
    }

    fn renamed(&self, value: Value) -> Value {
        self.renamed.get(&value).copied().unwrap_or(value)
    }

    fn segment_at(&self, block: usize) -> Option<usize> {
        self.graph.entries.iter().position(|&entry| entry == block)
    }
}

impl<E: Ends> Blocks for Segment<'_, E> {
    fn write(&mut self, builder: &mut Builder, block: usize) -> Exit {
        let graph = self.graph;
        let basic = &graph.blocks[self.blocks[block]];
        for operation in &basic.operations {
            let mut kind = operation.kind.clone();
            kind.operands_mut(&mut |value| *value = self.renamed(*value));
            let widths: Vec<Width> = operation
                .results
                .iter()
                .map(|value| builder.width(value))
                .collect();
            let results = builder.define(kind, widths);
            for (old, new) in operation.results.iter().zip(results.iter()) {
                self.renamed.insert(old, new);
            }
        }
        match &basic.end {
            &End::Goto(to) => match self.segment_at(to) {
                Some(next) => {
                    self.ends.go_on(builder, next);
                    Exit::Leave(self.end)
                }
                None => Exit::Goto(self.place(to)),
            },
            &End::Branch { condition, yes, no } => Exit::Branch {
                condition: self.renamed(condition),
                yes: self.place(yes),
                no: self.place(no),
            },
            End::Suspend(call, next) => {
                let mut call = (**call).clone();
                call.operands_mut(&mut |value| *value = self.renamed(*value));
                if let Some(next) = self.segment_at(*next) {
                    self.ends.suspend(builder, &call, next);
                }
                Exit::Leave(self.end)
            }
            End::Return => {
                self.ends.finish(builder);
                Exit::Leave(self.end)
            }
            End::Unreachable => Exit::Unreachable,
        }
    }

    fn jump(&mut self, _builder: &mut Builder, _from: usize, _to: usize) {}
}

/// Copies the body of a shader into `builder`, with values, arrays and labels of its own there.
pub(super) fn bring_in(builder: &mut Builder, shader: &crate::ir::Shader) -> Region {
    let own = builder.shader_mut();
    let value_base = crate::ir::number(own.widths.len());
    let local_base = crate::ir::number(own.locals.len());
    let label_base = own.next_label;
    own.widths.extend(&shader.widths);
    own.locals.extend(shader.locals.iter().cloned());
    own.next_label += shader.next_label;
    let mut body = shader.body.clone();
    body.for_each_mut(&mut |operation| {
        operation.results.first.0 += value_base;
        operation
            .kind
            .operands_mut(&mut |value| value.0 += value_base);
        match &mut operation.kind {
            Kind::ReadLocal { local, .. } | Kind::WriteLocal { local, .. } => {
                local.0 += local_base;
            }
            Kind::Block { label, .. } | Kind::Branch { label, .. } => label.0 += label_base,
            Kind::Loop {
                label, parameters, ..
            } => {
                label.0 += label_base;
                parameters.first.0 += value_base;
            }
            _ => {}
        }
    });
    body
}
