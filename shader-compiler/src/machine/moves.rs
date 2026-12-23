//! Puts moves made at the same time in an order in which no register is overwritten before it
//! is read.

use super::{Move, Register, Source};
use alloc::vec::Vec;

/// One of the moves in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ordered {
    Move(Move),
    /// The two registers change contents.
    Swap(Register, Register),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Unit {
    file: u8,
    at: u16,
}

impl Unit {
    const fn register(self) -> Register {
        Register::fixed(self.file, self.at, 1)
    }
}

/// The order for `moves`, whose registers are allocated. No register is written twice.
pub(crate) fn order(moves: &[Move]) -> Vec<Ordered> {
    let mut waiting: Vec<(Unit, Unit)> = Vec::new();
    let mut known = Vec::new();
    for one in moves {
        let Source::Register(from) = one.from else {
            known.push(Ordered::Move(*one));
            continue;
        };
        for unit in 0..u16::from(one.to.size) {
            let to = Unit {
                file: one.to.file,
                at: one.to.at() + unit,
            };
            let from = Unit {
                file: from.file,
                at: from.at() + unit,
            };
            if to != from {
                waiting.push((to, from));
            }
        }
    }
    let mut ordered = Vec::new();
    while !waiting.is_empty() {
        let free = waiting
            .iter()
            .position(|&(to, _)| waiting.iter().all(|&(_, from)| from != to));
        if let Some(index) = free {
            let (to, from) = waiting.remove(index);
            push(&mut ordered, to, from);
            continue;
        }
        let (to, from) = waiting.remove(0);
        ordered.push(Ordered::Swap(to.register(), from.register()));
        for (_, source) in &mut waiting {
            if *source == to {
                *source = from;
            } else if *source == from {
                *source = to;
            }
        }
        waiting.retain(|(to, from)| to != from);
    }
    ordered.append(&mut known);
    ordered
}

/// Adds a move of one unit, to the last move when it goes on from it.
fn push(ordered: &mut Vec<Ordered>, to: Unit, from: Unit) {
    if let Some(Ordered::Move(Move {
        to: last,
        from: Source::Register(source),
    })) = ordered.last_mut()
        && last.file == to.file
        && source.file == from.file
        && last.at() + u16::from(last.size) == to.at
        && source.at() + u16::from(source.size) == from.at
    {
        last.size += 1;
        source.size += 1;
        return;
    }
    ordered.push(Ordered::Move(Move {
        to: to.register(),
        from: Source::Register(from.register()),
    }));
}
