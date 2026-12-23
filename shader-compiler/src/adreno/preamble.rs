//! What is the same for every lane of a draw or a dispatch and can be known before they start:
//! one lane computes it, or loads it, once, and leaves it among the constants.

use super::instruction::{AdrenoInstruction, HALVED_WORDS, NOWHERE, Opcode, Operand, VECTOR};
use super::prepare::{Prepared, own};
use super::select::words_of;
use super::{AdrenoOptions, PUSH_CONSTANT_WORDS, USER_DATA_AT, UserData, glue, place_registers};
use crate::ir::{Kind, Operation, Region, Resource, Shader, Space, Value, Width};
use crate::machine::{Block, Place, Program, Step};
use crate::passes::Divergence;
use alloc::vec::Vec;

/// The byte of a buffer's descriptor its size is at.
pub(super) const BUFFER_SIZE_AT: u32 = 8;
/// The most words that are kept among the constants.
const MOST_WORDS: u16 = 128;

/// A word of a descriptor table: the byte it is at, after an offset if that isn't known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TableWord {
    table: u8,
    offset: Option<Value>,
    byte: u32,
}

impl TableWord {
    pub(super) fn at(known: &[Option<u64>], table: u8, offset: Value, byte: u32) -> Self {
        match known[offset.index()] {
            Some(start) => Self {
                table,
                offset: None,
                byte: byte.wrapping_add(start as u32),
            },
            None => Self {
                table,
                offset: Some(offset),
                byte,
            },
        }
    }
}

/// A word of a table, and how to reach it.
#[derive(Debug, Clone, Copy)]
struct TableLoad {
    word: TableWord,
    offset: Value,
    byte: u32,
}

/// What is computed before the lanes start.
#[derive(Default)]
pub(super) struct Preamble<'a> {
    /// By each value, whether it is computed there and nowhere else.
    pub is_computed: Vec<bool>,
    operations: Vec<&'a Operation>,
    /// The values the lanes read, and the constant each starts at.
    kept: Vec<(Value, u16)>,
    loads: Vec<(TableLoad, u16)>,
    words: u16,
}

/// Where a value can come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// Only from the lanes.
    Lanes,
    /// From the driver or the shader itself.
    Given,
    /// From an operation that can run before the lanes.
    Computed,
}

struct Finder<'a> {
    shader: &'a Shader,
    known: Vec<Option<u64>>,
    origins: Vec<Origin>,
    operations: Vec<&'a Operation>,
    loads: Vec<TableLoad>,
}

/// Whether lanes may end in `operation`.
fn may_end(operation: &Operation) -> bool {
    let mut ends = matches!(operation.kind, Kind::Return | Kind::Unreachable);
    for region in operation.kind.regions() {
        region.for_each(&mut |inner| ends |= matches!(inner.kind, Kind::Return));
    }
    ends
}

impl<'a> Finder<'a> {
    fn origin(&self, value: Value) -> Origin {
        self.origins[value.index()]
    }

    fn are_all_before(&self, operation: &Operation) -> bool {
        let mut are_all = true;
        operation
            .kind
            .operands(&mut |value| are_all &= self.origin(value) != Origin::Lanes);
        are_all
    }

    /// Where the results of `operation` can come from; `is_certain` is whether every lane runs
    /// it.
    fn origin_of(&self, operation: &Operation, is_certain: bool) -> Origin {
        let mut has_whole_words = true;
        for value in operation.results.iter() {
            let width = self.shader.width(value);
            has_whole_words &= matches!(width, Width::W32 | Width::W64);
        }
        match &operation.kind {
            Kind::Constant(_) | Kind::Undefined => Origin::Given,
            Kind::Own(asked) if asked.number == own::USER => Origin::Given,
            Kind::Alu { .. } => {
                let width = self.shader.width(operation.results.first);
                let is_whole = has_whole_words || width == Width::Bool;
                match is_whole && self.are_all_before(operation) {
                    true => Origin::Computed,
                    false => Origin::Lanes,
                }
            }
            Kind::Read {
                space: Space::PushConstant,
                address,
                ..
            } => {
                let is_there = self.known[address.index()].is_some_and(|start| {
                    start % 4 == 0 && start < u64::from(PUSH_CONSTANT_WORDS) * 4
                });
                match is_there && has_whole_words {
                    true => Origin::Given,
                    false => Origin::Lanes,
                }
            }
            Kind::Read {
                space,
                address,
                alignment,
                access,
            } => {
                let is_always_there = matches!(space, Space::Table(_) | Space::Constants);
                let is_constant =
                    is_always_there || matches!(space, Space::Global) && access.constant;
                let is_known = self.known[address.index()].is_some();
                let is_safe = is_certain || is_always_there && is_known;
                let is_whole = has_whole_words && *alignment >= 4;
                match is_constant && is_safe && is_whole && self.are_all_before(operation) {
                    true => Origin::Computed,
                    false => Origin::Lanes,
                }
            }
            _ => Origin::Lanes,
        }
    }

    /// Notes the words of tables `operation` needs that can be loaded before.
    fn find_loads(&mut self, operation: &Operation, is_certain: bool) {
        let byte = match operation.kind {
            Kind::BufferSize(_) => BUFFER_SIZE_AT,
            _ => 0,
        };
        let mut found = Vec::new();
        operation.kind.resources(&mut |resource| {
            if let Resource::Table {
                table,
                offset,
                divergent: false,
                ..
            } = *resource
            {
                found.push((table, offset));
            }
        });
        for (table, offset) in found {
            let is_known = self.known[offset.index()].is_some();
            let is_before = is_certain && self.origin(offset) != Origin::Lanes;
            let word = TableWord::at(&self.known, table, offset, byte);
            let is_new = self.loads.iter().all(|load| load.word != word);
            if is_new && (is_known || is_before) {
                self.loads.push(TableLoad { word, offset, byte });
            }
        }
    }

    fn find(&mut self, region: &'a Region, is_certain: bool) {
        let mut is_certain = is_certain;
        for operation in &region.operations {
            let origin = self.origin_of(operation, is_certain);
            for value in operation.results.iter() {
                self.origins[value.index()] = origin;
            }
            let is_word = matches!(operation.kind, Kind::Constant(_) | Kind::Undefined);
            match origin {
                Origin::Lanes => self.find_loads(operation, is_certain),
                _ if !is_word => self.operations.push(operation),
                _ => {}
            }
            for inner in operation.kind.regions() {
                self.find(inner, false);
            }
            is_certain &= !may_end(operation);
        }
    }

    /// The preamble that computes the first `count` operations that were found.
    fn plan(&self, count: usize) -> Preamble<'a> {
        let mut is_computed = alloc::vec![false; self.origins.len()];
        for operation in &self.operations[..count] {
            for value in operation.results.iter() {
                is_computed[value.index()] = self.origin(value) == Origin::Computed;
            }
        }
        let mut is_kept = alloc::vec![false; self.origins.len()];
        self.shader.body.for_each(&mut |operation| {
            let first = operation.results.iter().next();
            if first.is_none_or(|value| !is_computed[value.index()]) {
                operation
                    .kind
                    .operands(&mut |value| is_kept[value.index()] |= is_computed[value.index()]);
            }
        });
        let mut preamble = Preamble::default();
        let mut is_needed = is_kept.clone();
        for operation in &self.operations[..count] {
            for value in operation.results.iter() {
                if is_kept[value.index()] {
                    let words = words_of(self.shader.width(value));
                    preamble.kept.push((value, USER_DATA_AT + preamble.words));
                    preamble.words += u16::from(words);
                }
            }
        }
        for &load in &self.loads {
            let is_there =
                self.origin(load.offset) == Origin::Given || is_computed[load.offset.index()];
            if is_there && preamble.words < MOST_WORDS {
                preamble.loads.push((load, USER_DATA_AT + preamble.words));
                preamble.words += 1;
                is_needed[load.offset.index()] = true;
            }
        }
        for operation in self.operations.iter().rev() {
            if operation
                .results
                .iter()
                .any(|value| is_needed[value.index()])
            {
                preamble.operations.push(operation);
                operation
                    .kind
                    .operands(&mut |value| is_needed[value.index()] = true);
            }
        }
        preamble.operations.reverse();
        preamble.is_computed = is_computed;
        preamble
    }
}

impl<'a> Preamble<'a> {
    /// What of `shader` can be computed before its lanes, if anything.
    pub(super) fn of(shader: &'a Shader) -> Option<Self> {
        let count = shader.widths.len();
        let mut known = shader.constants();
        known.resize(count, None);
        shader.body.for_each(&mut |operation| {
            if matches!(operation.kind, Kind::Undefined) {
                known[operation.results.first.index()] = Some(0);
            }
        });
        let mut finder = Finder {
            shader,
            known,
            origins: alloc::vec![Origin::Lanes; count],
            operations: Vec::new(),
            loads: Vec::new(),
        };
        finder.find(&shader.body, true);
        let mut count = finder.operations.len();
        let mut plan = finder.plan(count);
        while plan.words > MOST_WORDS {
            count /= 2;
            plan = finder.plan(count);
        }
        (plan.words > 0).then_some(plan)
    }

    /// How many constants it writes.
    pub(super) const fn words(&self) -> u16 {
        self.words
    }

    /// The values it leaves for the lanes, and the constant each starts at.
    pub(super) fn kept_places(&self) -> impl Iterator<Item = (Value, u16)> {
        self.kept.iter().copied()
    }

    /// The words of tables it loads, and the constant each is left in.
    pub(super) fn loaded_places(&self) -> impl Iterator<Item = (TableWord, u16)> {
        self.loads.iter().map(|&(load, place)| (load.word, place))
    }
}

/// The code of a preamble, and the driver's words it reads.
pub(super) struct Written {
    pub program: Program<AdrenoInstruction>,
    pub user_data: Vec<UserData>,
}

/// The code of `plan`, unless it doesn't fit beside what the hardware put in registers for the
/// lanes.
pub(super) fn write(
    shader: &Shader,
    options: &AdrenoOptions<'_>,
    prepared: &Prepared,
    divergence: &Divergence,
    plan: &Preamble<'_>,
    lanes: u8,
) -> Option<Written> {
    let taken = prepared.preloaded_words();
    let units = glue::words_for(lanes).checked_sub(taken)?;
    let mut selector = super::selector(shader, options, prepared, divergence, plan);
    selector.is_computed.clear();
    selector.halved = HALVED_WORDS.checked_sub(taken)?;
    let mut left = plan.kept.iter().peekable();
    for operation in &plan.operations {
        selector.operation(operation);
        for value in operation.results.iter() {
            if let Some(&(_, place)) = left.next_if(|(kept, _)| *kept == value) {
                let words = selector.words(value);
                selector.store_constants(place, &words);
            }
        }
    }
    for &(load, place) in &plan.loads {
        let words = selector.table_words((load.word.table, load.offset), load.byte, 1);
        selector.store_constants(place, &words);
    }
    if selector.error.is_some() {
        return None;
    }
    let (mut program, user_data) = (selector.program, selector.user_data);
    let stored = place_registers(&mut program, units, 0).ok()?;
    if stored > 0 {
        return None;
    }
    move_up(&mut program, taken);
    Some(Written { program, user_data })
}

/// Has `program` keep clear of the first `taken` registers.
fn move_up(program: &mut Program<AdrenoInstruction>, taken: u16) {
    for step in program.blocks.iter_mut().flat_map(|block| &mut block.steps) {
        step.registers_mut(&mut |register, _| {
            if register.file == VECTOR
                && *register != NOWHERE
                && let Place::Fixed(at) = &mut register.place
            {
                *at += taken;
            }
        });
    }
}

/// `before`, which one lane runs once, and `main` after it, both with their registers.
pub(super) fn joined(
    before: Program<AdrenoInstruction>,
    main: Program<AdrenoInstruction>,
) -> Program<AdrenoInstruction> {
    let main_at = 1 + crate::ir::number(before.blocks.len());
    let mut start = Block::new(0);
    let leave = AdrenoInstruction::jump(Opcode::StartOnce, main_at);
    start.steps.push(Step::Own(leave));
    start.next = alloc::vec![1, main_at];
    let mut blocks = alloc::vec![start];
    blocks.extend(moved_down(before, 1));
    if let Some(last) = blocks.last_mut() {
        let end = AdrenoInstruction::new(Opcode::EndOnce, None, &[]);
        last.steps.push(Step::Own(end));
        last.next.push(main_at);
    }
    blocks.extend(moved_down(main, main_at));
    Program {
        blocks,
        virtuals: Vec::new(),
    }
}

/// The blocks of `program`, whose first one becomes number `first`.
fn moved_down(
    program: Program<AdrenoInstruction>,
    first: u32,
) -> impl Iterator<Item = Block<AdrenoInstruction>> {
    program.blocks.into_iter().map(move |mut block| {
        for step in &mut block.steps {
            if let Step::Own(own) = step
                && let Some(goal) = &mut own.goal
            {
                *goal += first;
            }
        }
        for next in block.next.iter_mut().chain(&mut block.beside) {
            *next += first;
        }
        block
    })
}

impl super::select::Selector<'_> {
    /// Leaves `words` among the constants from `place` on.
    fn store_constants(&mut self, place: u16, words: &[Operand]) {
        let data = Operand::of(self.in_vector(words));
        let own = AdrenoInstruction::new(Opcode::StoreConstant, None, &[data]);
        self.push(own.at(place.into()));
    }
}
