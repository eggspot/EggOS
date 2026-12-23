//! Gives every virtual register a place. Each gets one for its whole life, the hardest to place
//! first; one that is worth more takes the place of those worth less, and what finds none is
//! kept in memory between its uses.

use super::liveness::{Liveness, Span, liveness};
use super::moves::{Ordered, order};
use super::{
    File, Instruction, Move, Place, Program, Register, Role, Source, Step, Virtual, define,
};
use alloc::collections::{BTreeMap, BTreeSet, BinaryHeap};
use alloc::vec::Vec;

const MOST_ROUNDS: usize = 24;
const LOOP_WORTH: u64 = 10;
const DEEPEST_COUNTED: u8 = 6;
const KEPT: u64 = u64::MAX;

/// How a GPU moves and stores registers.
pub(crate) trait Mover<I> {
    /// Moves `from` to `to`, whose registers are allocated.
    fn move_to(&mut self, to: Register, from: Source, steps: &mut Vec<I>);

    /// Exchanges two registers of one unit each.
    fn swap(&mut self, a: Register, b: Register, steps: &mut Vec<I>);

    /// Stores `from` at `slot`, counted in units of its file, with new registers where it needs
    /// some.
    fn store(
        &mut self,
        slot: u32,
        from: Register,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<I>>,
    );

    /// Loads `to` from `slot`.
    fn load(
        &mut self,
        slot: u32,
        to: Register,
        virtuals: &mut Scratch<'_>,
        steps: &mut Vec<Step<I>>,
    );
}

/// Makes the registers a store or a load needs.
pub(crate) struct Scratch<'a>(&'a mut Vec<Virtual>);

impl Scratch<'_> {
    pub(crate) fn define(&mut self, file: u8, size: u8, align: u8) -> Register {
        let register = Virtual {
            file,
            size,
            align,
            reach: u16::MAX,
            is_kept: true,
        };
        define(self.0, register)
    }
}

/// What a program took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Taken {
    /// How many units of each file, from the first on.
    pub units: Vec<u16>,
    /// How many units of each file are stored.
    pub slots: Vec<u32>,
}

/// More registers must be held at once than there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutOfRegisters;

/// Who holds a unit of a file, and when.
struct Held {
    /// By the point each span starts at: its end and the virtual register, or none for a fixed
    /// one.
    spans: BTreeMap<u32, (u32, Option<u32>)>,
}

impl Held {
    /// Calls `visit` with each holder during `span`.
    fn during(&self, span: Span, visit: &mut impl FnMut(Option<u32>)) {
        let before = self.spans.range(..=span.0).next_back();
        if let Some((_, &(end, holder))) = before
            && end > span.0
        {
            visit(holder);
        }
        for (_, &(_, holder)) in self.spans.range(span.0 + 1..span.1.max(span.0 + 1)) {
            visit(holder);
        }
    }
}

/// Another register one is moved to or from: it would like the unit `offset` after that one's
/// first.
#[derive(Clone, Copy)]
struct Partner {
    place: Place,
    offset: i32,
    worth: u64,
}

struct Allocator<'a> {
    files: &'a [File],
    virtuals: &'a [Virtual],
    live: Liveness,
    worth: Vec<u64>,
    partners: Vec<Vec<Partner>>,
    held: Vec<Vec<Held>>,
    places: Vec<Option<u16>>,
}

/// How often a step of a block this deep in loops runs, roughly.
fn frequency(depth: u8) -> u64 {
    LOOP_WORTH.pow(u32::from(depth.min(DEEPEST_COUNTED)))
}

/// What keeping each virtual register is worth, for how much it takes.
fn worths<I: Instruction>(program: &Program<I>, live: &Liveness) -> Vec<u64> {
    let mut uses = alloc::vec![0u64; program.virtuals.len()];
    for block in &program.blocks {
        for step in &block.steps {
            step.registers(&mut |register, _| {
                if let Place::Virtual { number, .. } = register.place {
                    uses[number as usize] += frequency(block.depth);
                }
            });
        }
    }
    uses.iter()
        .zip(&program.virtuals)
        .zip(&live.virtuals)
        .map(|((&uses, register), spans)| {
            let length: u64 = spans
                .iter()
                .map(|&(start, end)| u64::from(end - start))
                .sum();
            match register.is_kept {
                true => KEPT,
                false => (uses << 16) / (length + 1) / u64::from(register.size),
            }
        })
        .collect()
}

fn partners<I: Instruction>(program: &Program<I>) -> Vec<Vec<Partner>> {
    let mut partners: Vec<Vec<Partner>> = alloc::vec![Vec::new(); program.virtuals.len()];
    let mut link = |of: Register, with: Register, worth: u64| {
        let Place::Virtual { number, part } = of.place else {
            return;
        };
        let (place, with_part) = match with.place {
            Place::Virtual { number, part } => (Place::Virtual { number, part: 0 }, part),
            Place::Fixed(_) => (with.place, 0),
        };
        if of.file == with.file {
            partners[number as usize].push(Partner {
                place,
                offset: i32::from(with_part) - i32::from(part),
                worth,
            });
        }
    };
    for block in &program.blocks {
        for step in &block.steps {
            let Step::Moves(moves) = step else {
                continue;
            };
            for one in moves {
                if let Source::Register(from) = one.from {
                    link(one.to, from, frequency(block.depth));
                    link(from, one.to, frequency(block.depth));
                }
            }
        }
    }
    for list in &mut partners {
        list.sort_by_key(|partner| core::cmp::Reverse(partner.worth));
    }
    partners
}

impl Allocator<'_> {
    fn holders(&self, number: u32, at: u16) -> Option<BTreeSet<u32>> {
        let register = self.virtuals[number as usize];
        let mut holders = BTreeSet::new();
        let mut is_fixed = false;
        for unit in at..at + u16::from(register.size) {
            let held = &self.held[usize::from(register.file)][usize::from(unit)];
            for &span in &self.live.virtuals[number as usize] {
                held.during(span, &mut |holder| match holder {
                    Some(holder) => {
                        holders.insert(holder);
                    }
                    None => is_fixed = true,
                });
            }
            if is_fixed {
                return None;
            }
        }
        Some(holders)
    }

    /// How many units of its file `register` may lie among.
    fn units_for(&self, register: Virtual) -> u16 {
        self.files[usize::from(register.file)]
            .units
            .min(register.reach)
    }

    fn fits(&self, number: u32, at: i32) -> Option<u16> {
        let register = self.virtuals[number as usize];
        let units = self.units_for(register);
        let at = u16::try_from(at).ok()?;
        (at % u16::from(register.align) == 0 && at + u16::from(register.size) <= units)
            .then_some(at)
    }

    fn liked(&self, number: u32) -> Option<u16> {
        self.partners[number as usize]
            .iter()
            .filter_map(|partner| {
                let first = match partner.place {
                    Place::Virtual { number, .. } => self.places[number as usize]?,
                    Place::Fixed(at) => at,
                };
                self.fits(number, i32::from(first) + partner.offset)
            })
            .find(|&at| {
                self.holders(number, at)
                    .is_some_and(|holders| holders.is_empty())
            })
    }

    fn put(&mut self, number: u32, at: u16) {
        let register = self.virtuals[number as usize];
        self.places[number as usize] = Some(at);
        for unit in at..at + u16::from(register.size) {
            let held = &mut self.held[usize::from(register.file)][usize::from(unit)];
            for &(start, end) in &self.live.virtuals[number as usize] {
                held.spans.insert(start, (end, Some(number)));
            }
        }
    }

    fn take(&mut self, number: u32) {
        let register = self.virtuals[number as usize];
        let Some(at) = self.places[number as usize].take() else {
            return;
        };
        for unit in at..at + u16::from(register.size) {
            let held = &mut self.held[usize::from(register.file)][usize::from(unit)];
            for &(start, _) in &self.live.virtuals[number as usize] {
                held.spans.remove(&start);
            }
        }
    }

    /// Finds a place for `number`, taking it from registers worth less if it must, which are
    /// given back; none when there is none.
    fn place(&mut self, number: u32) -> Option<BTreeSet<u32>> {
        if let Some(at) = self.liked(number) {
            self.put(number, at);
            return Some(BTreeSet::new());
        }
        let register = self.virtuals[number as usize];
        let units = self.units_for(register);
        let mut best: Option<(u64, u16, BTreeSet<u32>)> = None;
        for at in (0..units).step_by(usize::from(register.align)) {
            if at + u16::from(register.size) > units {
                break;
            }
            let Some(holders) = self.holders(number, at) else {
                continue;
            };
            if holders.is_empty() {
                self.put(number, at);
                return Some(holders);
            }
            let cost = holders
                .iter()
                .map(|&holder| self.worth[holder as usize])
                .fold(0, u64::max);
            if cost < self.worth[number as usize]
                && best.as_ref().is_none_or(|(least, ..)| cost < *least)
            {
                best = Some((cost, at, holders));
            }
        }
        let (_, at, holders) = best?;
        for &holder in &holders {
            self.take(holder);
        }
        self.put(number, at);
        Some(holders)
    }

    /// Places everything it can and gives back what it couldn't.
    fn run(&mut self) -> Result<Vec<u32>, OutOfRegisters> {
        let size = |number: u32| {
            let length: u64 = self.live.virtuals[number as usize]
                .iter()
                .map(|&(start, end)| u64::from(end - start))
                .sum();
            (self.virtuals[number as usize].size, length)
        };
        let sizes: Vec<(u8, u64)> = (0..crate::ir::number(self.virtuals.len()))
            .map(size)
            .collect();
        let key = |number: u32| {
            let (size, length) = sizes[number as usize];
            (size, length, core::cmp::Reverse(number))
        };
        let mut waiting: BinaryHeap<_> = (0..crate::ir::number(self.virtuals.len()))
            .filter(|&number| !self.live.virtuals[number as usize].is_empty())
            .map(key)
            .collect();
        let mut without = Vec::new();
        while let Some((_, _, core::cmp::Reverse(number))) = waiting.pop() {
            match self.place(number) {
                Some(displaced) => waiting.extend(displaced.into_iter().map(key)),
                None if self.virtuals[number as usize].is_kept => return Err(OutOfRegisters),
                None => without.push(number),
            }
        }
        Ok(without)
    }
}

/// Gives every register of `program` a place in `files`, and writes its moves as instructions.
///
/// # Errors
/// When one instruction needs more registers at once than there are.
pub(crate) fn allocate<I: Instruction>(
    program: &mut Program<I>,
    files: &[File],
    mover: &mut impl Mover<I>,
) -> Result<Taken, OutOfRegisters> {
    let mut slots = alloc::vec![0u32; files.len()];
    for _ in 0..MOST_ROUNDS {
        let live = liveness(program, files);
        let worth = worths(program, &live);
        let mut held: Vec<Vec<Held>> = files
            .iter()
            .map(|file| {
                (0..file.units)
                    .map(|_| Held {
                        spans: BTreeMap::new(),
                    })
                    .collect()
            })
            .collect();
        for (&(file, unit), spans) in &live.fixed {
            let unit = held
                .get_mut(usize::from(file))
                .and_then(|units| units.get_mut(usize::from(unit)));
            if let Some(unit) = unit {
                for &(start, end) in spans {
                    unit.spans.insert(start, (end, None));
                }
            }
        }
        let mut allocator = Allocator {
            files,
            virtuals: &program.virtuals,
            live,
            worth,
            partners: partners(program),
            held,
            places: alloc::vec![None; program.virtuals.len()],
        };
        let without = allocator.run()?;
        let places = allocator.places;
        if without.is_empty() {
            let units = fix(program, files, &places);
            write_moves(program, mover);
            return Ok(Taken { units, slots });
        }
        for number in without {
            keep_in_memory(program, number, &mut slots, mover);
        }
    }
    Err(OutOfRegisters)
}

/// Writes the places into the instructions and gives back how much of each file is used.
fn fix<I: Instruction>(
    program: &mut Program<I>,
    files: &[File],
    places: &[Option<u16>],
) -> Vec<u16> {
    let mut used = alloc::vec![0u16; files.len()];
    for block in &mut program.blocks {
        for step in &mut block.steps {
            step.registers_mut(&mut |register, _| {
                if let Place::Virtual { number, part } = register.place {
                    let first = places[number as usize].unwrap_or(0);
                    register.place = Place::Fixed(first + u16::from(part));
                }
                if let Some(used) = used.get_mut(usize::from(register.file)) {
                    *used = (*used).max(register.at() + u16::from(register.size));
                }
            });
        }
    }
    used
}

fn write_moves<I>(program: &mut Program<I>, mover: &mut impl Mover<I>) {
    for block in &mut program.blocks {
        let mut steps = Vec::with_capacity(block.steps.len());
        for step in core::mem::take(&mut block.steps) {
            let moves = match step {
                Step::Moves(moves) => moves,
                own => {
                    steps.push(own);
                    continue;
                }
            };
            let mut written = Vec::new();
            for one in order(&moves) {
                match one {
                    Ordered::Move(Move { to, from }) => mover.move_to(to, from, &mut written),
                    Ordered::Swap(a, b) => mover.swap(a, b, &mut written),
                }
            }
            steps.extend(written.into_iter().map(Step::Own));
        }
        block.steps = steps;
    }
}

/// The step that gives virtual register `number` its value, when there is only one and it can
/// run again anywhere.
fn repeated<I: Instruction>(program: &Program<I>, number: u32) -> Option<Step<I>> {
    let mut found = None;
    let whole = program.virtuals[number as usize].size;
    for step in program.blocks.iter().flat_map(|block| &block.steps) {
        let mut is_written = false;
        step.registers(&mut |register, role| {
            is_written |= !matches!(role, Role::Use | Role::LateUse)
                && matches!(register.place, Place::Virtual { number: of, .. } if of == number);
        });
        if !is_written {
            continue;
        }
        let mine = match step {
            Step::Own(own) => own.is_repeatable().then(|| step.clone()),
            Step::Moves(moves) => {
                let mine: Vec<Move> = moves
                    .iter()
                    .filter(|one| {
                        matches!(one.to.place, Place::Virtual { number: of, .. } if of == number)
                    })
                    .copied()
                    .collect();
                mine.iter()
                    .all(|one| matches!(one.from, Source::Bits(_)))
                    .then_some(Step::Moves(mine))
            }
        };
        if found.is_some() || !step.defines_whole(number, whole) {
            return None;
        }
        found = Some(mine?);
    }
    found
}

/// Has virtual register `number` in a register only at each step that uses it.
fn keep_in_memory<I: Instruction>(
    program: &mut Program<I>,
    number: u32,
    slots: &mut [u32],
    mover: &mut impl Mover<I>,
) {
    let old = program.virtuals[number as usize];
    let repeated = repeated(program, number);
    let slot = match repeated {
        Some(_) => 0,
        None => {
            let next = &mut slots[usize::from(old.file)];
            let slot = next.next_multiple_of(u32::from(old.align));
            *next = slot + u32::from(old.size);
            slot
        }
    };
    let rename = |step: &mut Step<I>, new: Register| {
        step.registers_mut(&mut |register, _| {
            if let Place::Virtual { number: of, part } = register.place
                && of == number
            {
                *register = new.part(part, register.size);
            }
        });
    };
    let Program { blocks, virtuals } = program;
    for block in blocks {
        let mut steps = Vec::with_capacity(block.steps.len());
        for mut step in core::mem::take(&mut block.steps) {
            let (mut is_read, mut is_written) = (false, false);
            step.registers(&mut |register, role| {
                if matches!(register.place, Place::Virtual { number: of, .. } if of == number) {
                    is_read |= !matches!(role, Role::Define | Role::EarlyDefine);
                    is_written |= !matches!(role, Role::Use | Role::LateUse);
                }
            });
            if !is_read && !is_written {
                steps.push(step);
                continue;
            }
            if is_written && repeated.is_some() {
                if let Step::Moves(moves) = &mut step {
                    moves.retain(|one| {
                        !matches!(one.to.place, Place::Virtual { number: of, .. } if of == number)
                    });
                    if !moves.is_empty() {
                        steps.push(step);
                    }
                }
                continue;
            }
            is_read |= is_written && !step.defines_whole(number, old.size);
            let kept = Virtual {
                is_kept: true,
                ..old
            };
            let new = define(virtuals, kept);
            if is_read {
                match &repeated {
                    Some(repeated) => {
                        let mut again = repeated.clone();
                        rename(&mut again, new);
                        steps.push(again);
                    }
                    None => mover.load(slot, new, &mut Scratch(virtuals), &mut steps),
                }
            }
            rename(&mut step, new);
            steps.push(step);
            if is_written {
                mover.store(slot, new, &mut Scratch(virtuals), &mut steps);
            }
        }
        block.steps = steps;
    }
}
