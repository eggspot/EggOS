//! What the back ends share below the form: programs of a GPU's own instructions in blocks,
//! with as many registers as they like, and the steps that make them fit the ones it has.
//!
//! A back end writes a [`Program`] with virtual registers, may have [`schedule::schedule`]
//! reorder it, and calls [`allocate::allocate`]. A register file is either each invocation's
//! own, or uniform: shared by all that run together, and so in use on both sides of a branch
//! that invocations take apart. A block's `next` are the blocks an invocation goes on to; its
//! `beside` the further ones the machine itself runs into, which only uniform files follow.

pub(crate) mod allocate;
#[cfg(test)]
pub(crate) mod cases;
pub(crate) mod clean;
pub(crate) mod follow;
pub(crate) mod liveness;
pub(crate) mod moves;
pub(crate) mod schedule;
#[cfg(test)]
mod tests;
pub(crate) mod turns;
pub(crate) mod uniform;

use alloc::vec::Vec;

/// Where a register is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Place {
    /// Part of a virtual register, from this unit of it on.
    Virtual { number: u32, part: u8 },
    /// The unit of the file it starts at.
    Fixed(u16),
}

/// One or more consecutive units of a register file. A file past the ones a [`File`] is given
/// for is not allocated: flags and masks an instruction names by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Register {
    pub place: Place,
    pub file: u8,
    pub size: u8,
}

impl Register {
    /// `size` units of `file` from `at` on.
    pub(crate) const fn fixed(file: u8, at: u16, size: u8) -> Self {
        Self {
            place: Place::Fixed(at),
            file,
            size,
        }
    }

    /// `size` of its units from unit `part` on.
    pub(crate) const fn part(self, part: u8, size: u8) -> Self {
        debug_assert!(part + size <= self.size);
        let place = match self.place {
            Place::Virtual {
                number,
                part: first,
            } => Place::Virtual {
                number,
                part: first + part,
            },
            Place::Fixed(at) => Place::Fixed(at + part as u16),
        };
        Self {
            place,
            size,
            ..self
        }
    }

    /// The unit it starts at, once it has one.
    ///
    /// # Panics
    /// Before registers are allocated.
    pub(crate) fn at(self) -> u16 {
        match self.place {
            Place::Fixed(at) => at,
            Place::Virtual { .. } => panic!("registers have been allocated"),
        }
    }
}

/// A register that has no place yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Virtual {
    pub file: u8,
    pub size: u8,
    /// Its first unit's number is a multiple of this.
    pub align: u8,
    /// It lies among this many first units of its file, or anywhere when there are fewer.
    pub reach: u16,
    /// Whether it must stay in registers: it is what a spilled one is loaded into.
    pub is_kept: bool,
}

/// What a move takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Register(Register),
    /// These bits, for all the units of the target together.
    Bits(u32),
}

/// One of several moves made at the same time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Move {
    pub to: Register,
    pub from: Source,
}

/// How an instruction uses a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// Read before any result is written.
    Use,
    /// Read while results are written already, so it shares no register with them.
    LateUse,
    /// Written once every [`Role::Use`] is read.
    Define,
    /// Written while arguments are still read.
    EarlyDefine,
    /// Read and written.
    Update,
}

/// A GPU's instruction.
pub(crate) trait Instruction: Clone {
    /// Calls `visit` with each register it uses.
    fn registers(&self, visit: &mut dyn FnMut(Register, Role));

    /// The same, to change them.
    fn registers_mut(&mut self, visit: &mut dyn FnMut(&mut Register, Role));

    /// Whether running it again elsewhere gives the same result: it reads no register and no
    /// memory that changes.
    fn is_repeatable(&self) -> bool {
        false
    }
}

/// One step of a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step<I> {
    Own(I),
    Moves(Vec<Move>),
}

impl<I: Instruction> Step<I> {
    /// Calls `visit` with each register it uses. Moves that write all of a virtual register
    /// between them each count as writing it whole: see [`Step::defines_whole`].
    pub(crate) fn registers(&self, visit: &mut dyn FnMut(Register, Role)) {
        match self {
            Step::Own(own) => own.registers(visit),
            Step::Moves(moves) => {
                for one in moves {
                    if let Source::Register(from) = one.from {
                        visit(from, Role::Use);
                    }
                }
                for one in moves {
                    visit(one.to, Role::Define);
                }
            }
        }
    }

    pub(crate) fn registers_mut(&mut self, visit: &mut dyn FnMut(&mut Register, Role)) {
        match self {
            Step::Own(own) => own.registers_mut(visit),
            Step::Moves(moves) => {
                for one in moves.iter_mut() {
                    if let Source::Register(from) = &mut one.from {
                        visit(from, Role::Use);
                    }
                }
                for one in moves {
                    visit(&mut one.to, Role::Define);
                }
            }
        }
    }

    /// Whether what it writes to virtual register `number`, of `size` units, is all of it.
    pub(crate) fn defines_whole(&self, number: u32, size: u8) -> bool {
        let mut written = 0u128;
        self.registers(&mut |register, role| {
            if let Place::Virtual { number: of, part } = register.place
                && of == number
                && matches!(role, Role::Define | Role::EarlyDefine)
            {
                written |= units(part, register.size);
            }
        });
        written == units(0, size)
    }
}

/// A bit for each of `size` units from `first` on.
const fn units(first: u8, size: u8) -> u128 {
    match size {
        0 => 0,
        _ => (u128::MAX >> (128 - size as u32)) << first,
    }
}

/// Steps run one after another, a jump only at the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Block<I> {
    pub steps: Vec<Step<I>>,
    /// The blocks an invocation goes on to.
    pub next: Vec<u32>,
    /// Further blocks the machine runs into, for other invocations.
    pub beside: Vec<u32>,
    /// How many loops it is in.
    pub depth: u8,
}

impl<I> Block<I> {
    /// A block with nothing in it.
    pub(crate) const fn new(depth: u8) -> Self {
        Self {
            steps: Vec::new(),
            next: Vec::new(),
            beside: Vec::new(),
            depth,
        }
    }
}

/// A shader in a GPU's own instructions, its blocks in the order they are laid out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Program<I> {
    pub blocks: Vec<Block<I>>,
    pub virtuals: Vec<Virtual>,
}

impl<I> Program<I> {
    /// A program with one empty block.
    pub(crate) fn new() -> Self {
        Self {
            blocks: alloc::vec![Block::new(0)],
            virtuals: Vec::new(),
        }
    }

    /// A new virtual register.
    pub(crate) fn define(&mut self, file: u8, size: u8, align: u8) -> Register {
        self.define_within(file, size, align, u16::MAX)
    }

    /// The same among the first `reach` units of its file.
    pub(crate) fn define_within(&mut self, file: u8, size: u8, align: u8, reach: u16) -> Register {
        let register = Virtual {
            file,
            size,
            align,
            reach,
            is_kept: false,
        };
        define(&mut self.virtuals, register)
    }

    /// Adds a step to the last block.
    pub(crate) fn push(&mut self, step: Step<I>) {
        if let Some(block) = self.blocks.last_mut() {
            block.steps.push(step);
        }
    }

    /// The number of the last block.
    pub(crate) fn current(&self) -> u32 {
        crate::ir::number(self.blocks.len()) - 1
    }

    /// Starts a block after the last one and gives back its number.
    pub(crate) fn begin(&mut self, depth: u8) -> u32 {
        self.blocks.push(Block::new(depth));
        self.current()
    }

    /// Has invocations go on from block `from` to block `to`.
    pub(crate) fn follow(&mut self, from: u32, to: u32) {
        add(&mut self.blocks[from as usize].next, to);
    }

    /// Has the machine run from block `from` into block `to` for other invocations.
    pub(crate) fn pass(&mut self, from: u32, to: u32) {
        add(&mut self.blocks[from as usize].beside, to);
    }
}

fn add(list: &mut Vec<u32>, to: u32) {
    if !list.contains(&to) {
        list.push(to);
    }
}

fn define(virtuals: &mut Vec<Virtual>, register: Virtual) -> Register {
    let number = crate::ir::number(virtuals.len());
    virtuals.push(register);
    Register {
        place: Place::Virtual { number, part: 0 },
        file: register.file,
        size: register.size,
    }
}

/// A register file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct File {
    /// How many units a program may use.
    pub units: u16,
    /// Whether all invocations that run together share it.
    pub is_uniform: bool,
}
