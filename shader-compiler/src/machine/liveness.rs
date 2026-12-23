//! Finds from where to where in a program each register holds something still needed.

use super::{File, Instruction, Place, Program, Role};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Steps from its first point up to its second. Step `n` reads at point `2n` and writes at
/// `2n + 1`.
pub(crate) type Span = (u32, u32);

/// The spans of every register, in order and apart from each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Liveness {
    /// Of each virtual register.
    pub virtuals: Vec<Vec<Span>>,
    /// Of each unit instructions name by itself, by file and unit.
    pub fixed: BTreeMap<(u8, u16), Vec<Span>>,
    /// The virtual registers in use at the start of each block, a bit each.
    pub entering: Vec<Bits>,
}

/// A set of numbers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Bits(Vec<u64>);

impl Bits {
    fn of(count: usize) -> Self {
        Self(alloc::vec![0; count.div_ceil(64)])
    }

    pub(crate) fn has(&self, number: u32) -> bool {
        self.0
            .get(number as usize / 64)
            .is_some_and(|word| word >> (number % 64) & 1 != 0)
    }

    pub(crate) fn insert(&mut self, number: u32) {
        self.0[number as usize / 64] |= 1 << (number % 64);
    }

    pub(crate) fn remove(&mut self, number: u32) {
        self.0[number as usize / 64] &= !(1 << (number % 64));
    }

    /// Adds what `other` has, as far as `mask` has it too.
    fn add(&mut self, other: &Self, mask: Option<&Self>) {
        for (index, (word, &more)) in self.0.iter_mut().zip(&other.0).enumerate() {
            *word |= more & mask.map_or(u64::MAX, |mask| mask.0[index]);
        }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = u32> {
        (0..).zip(&self.0).flat_map(|(index, &word)| {
            (0..64)
                .filter(move |bit| word >> bit & 1 != 0)
                .map(move |bit| index * 64 + bit)
        })
    }
}

/// What a step does to a register as a whole.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Touch {
    /// It starts here: the point it is written at.
    written: Option<u32>,
    /// What it held is needed up to this point.
    read: Option<u32>,
}

/// Puts together what a step at `point` does to each virtual register and each fixed unit.
fn touches<I: Instruction>(
    program: &Program<I>,
    step: &super::Step<I>,
    point: u32,
) -> (BTreeMap<u32, Touch>, BTreeMap<(u8, u16), Touch>) {
    let none = Touch {
        written: None,
        read: None,
    };
    let mut virtuals: BTreeMap<u32, Touch> = BTreeMap::new();
    let mut fixed: BTreeMap<(u8, u16), Touch> = BTreeMap::new();
    let mut note = |touch: &mut Touch, role: Role, is_whole: bool| {
        let (written, read) = match role {
            Role::Use => (None, Some(point + 1)),
            Role::LateUse => (None, Some(point + 2)),
            Role::Define if is_whole => (Some(point + 1), None),
            Role::EarlyDefine if is_whole => (Some(point), None),
            Role::Define | Role::EarlyDefine | Role::Update => (None, Some(point + 2)),
        };
        if let Some(written) = written {
            touch.written = Some(touch.written.map_or(written, |at| at.min(written)));
        }
        touch.read = touch.read.max(read);
    };
    step.registers(&mut |register, role| match register.place {
        Place::Virtual { number, .. } => {
            let whole = program.virtuals[number as usize].size;
            let is_whole = register.size == whole || step.defines_whole(number, whole);
            note(virtuals.entry(number).or_insert(none), role, is_whole);
        }
        Place::Fixed(at) => {
            for unit in at..at + u16::from(register.size) {
                note(
                    fixed.entry((register.file, unit)).or_insert(none),
                    role,
                    true,
                );
            }
        }
    });
    (virtuals, fixed)
}

/// Finds the spans in `program`, whose files are `files`.
pub(crate) fn liveness<I: Instruction>(program: &Program<I>, files: &[File]) -> Liveness {
    let count = program.virtuals.len();
    let mut uniform = Bits::of(count);
    for (number, register) in (0..).zip(&program.virtuals) {
        if files[usize::from(register.file)].is_uniform {
            uniform.insert(number);
        }
    }
    let mut needed = Vec::with_capacity(program.blocks.len());
    let mut written = Vec::with_capacity(program.blocks.len());
    for block in &program.blocks {
        let (mut needs, mut writes) = (Bits::of(count), Bits::of(count));
        for step in &block.steps {
            for (number, touch) in touches(program, step, 0).0 {
                if touch.read.is_some() && !writes.has(number) {
                    needs.insert(number);
                }
                if touch.written.is_some() {
                    writes.insert(number);
                }
            }
        }
        needed.push(needs);
        written.push(writes);
    }
    let mut entering = needed;
    let mut is_changed = true;
    while core::mem::take(&mut is_changed) {
        for index in (0..program.blocks.len()).rev() {
            let mut live = leaving(program, &entering, &uniform, index);
            for (word, &gone) in live.0.iter_mut().zip(&written[index].0) {
                *word &= !gone;
            }
            let before = entering[index].clone();
            entering[index].add(&live, None);
            is_changed |= entering[index] != before;
        }
    }
    let mut found = Liveness {
        virtuals: alloc::vec![Vec::new(); count],
        fixed: BTreeMap::new(),
        entering,
    };
    let mut start = 0;
    for (index, block) in program.blocks.iter().enumerate() {
        let end = start + 2 * crate::ir::number(block.steps.len());
        let live = leaving(program, &found.entering, &uniform, index);
        let mut open: BTreeMap<u32, u32> = live.iter().map(|number| (number, end)).collect();
        let mut open_fixed: BTreeMap<(u8, u16), u32> = BTreeMap::new();
        for (place, step) in (0..)
            .zip(&block.steps)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let (virtuals, fixed) = touches(program, step, start + 2 * place);
            for (number, touch) in virtuals {
                if let Some(span) = close(&mut open, number, touch) {
                    found.virtuals[number as usize].push(span);
                }
            }
            for (unit, touch) in fixed {
                if let Some(span) = close(&mut open_fixed, unit, touch) {
                    found.fixed.entry(unit).or_default().push(span);
                }
            }
        }
        for (number, until) in open {
            found.virtuals[number as usize].push((start, until));
        }
        for (unit, until) in open_fixed {
            found.fixed.entry(unit).or_default().push((start, until));
        }
        start = end;
    }
    for spans in found.virtuals.iter_mut().chain(found.fixed.values_mut()) {
        join(spans);
    }
    found
}

/// Follows a register up past a step that does `touch` to it, and gives back the span that
/// starts there.
fn close<K: Ord + Copy>(open: &mut BTreeMap<K, u32>, key: K, touch: Touch) -> Option<Span> {
    let span = touch.written.map(|written| {
        let until = open.remove(&key).unwrap_or(0);
        (written, until.max((written | 1) + 1))
    });
    if let Some(read) = touch.read {
        let until = open.entry(key).or_insert(read);
        *until = read.max(*until);
    }
    span
}

fn leaving<I>(program: &Program<I>, entering: &[Bits], uniform: &Bits, index: usize) -> Bits {
    let mut live = Bits::of(program.virtuals.len());
    let block = &program.blocks[index];
    for &next in &block.next {
        live.add(&entering[next as usize], None);
    }
    for &beside in &block.beside {
        live.add(&entering[beside as usize], Some(uniform));
    }
    live
}

/// Sorts spans and joins those that touch.
fn join(spans: &mut Vec<Span>) {
    spans.sort_unstable();
    let mut joined: Vec<Span> = Vec::with_capacity(spans.len());
    for &(start, end) in spans.iter() {
        match joined.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => joined.push((start, end)),
        }
    }
    *spans = joined;
}
