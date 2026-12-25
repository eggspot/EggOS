//! Puts in the waits for what other units do in their own time. The hardware counts messages in
//! two slots, up to eight in each, and an instruction waits for a whole slot.

use super::encode::half_of;
use super::instruction::{AppleInstruction, Opcode};
use crate::machine::follow::{Follower, follow};
use crate::machine::{Instruction, Program, Register};
use alloc::vec::Vec;

const HALVES: usize = 256;
const SLOTS: usize = 2;
const MOST_IN_SLOT: u8 = 8;

/// The slots a register or a kind of memory is waited for in, a bit each, and how many messages
/// each slot has.
#[derive(Clone, PartialEq, Eq)]
struct Board {
    halves: Vec<u8>,
    stack_stores: u8,
    counts: [u8; SLOTS],
}

/// The halves of a register, which a result of halves may have fewer of.
fn halves_of(register: Register) -> core::ops::Range<usize> {
    let first = usize::from(half_of(register));
    first..first + usize::from(register.size) * 2
}

impl Board {
    fn new() -> Self {
        Self {
            halves: alloc::vec![0; HALVES],
            stack_stores: 0,
            counts: [0; SLOTS],
        }
    }

    /// The slots `own` must wait for.
    fn need(&self, own: &AppleInstruction) -> u8 {
        let mut need = 0;
        own.registers(&mut |register, _| {
            for half in halves_of(register) {
                need |= self.halves[half];
            }
        });
        match own.opcode {
            Opcode::LoadStack(_) => need |= self.stack_stores,
            Opcode::MeetWorkgroup | Opcode::Fence(_) => {
                for (slot, &count) in self.counts.iter().enumerate() {
                    need |= u8::from(count > 0) << slot;
                }
            }
            _ => {}
        }
        need
    }

    fn wait_for(&mut self, slot: usize) {
        for mask in &mut self.halves {
            *mask &= !(1 << slot);
        }
        self.stack_stores &= !(1 << slot);
        self.counts[slot] = 0;
    }
}

impl Follower<AppleInstruction> for Board {
    fn meet(&mut self, other: &Self) -> bool {
        let before = self.clone();
        for (mask, more) in self.halves.iter_mut().zip(&other.halves) {
            *mask |= more;
        }
        self.stack_stores |= other.stack_stores;
        for (count, &more) in self.counts.iter_mut().zip(&other.counts) {
            *count = (*count).max(more);
        }
        *self != before
    }

    fn pass(&mut self, own: &mut AppleInstruction, before: &mut Vec<AppleInstruction>) -> bool {
        let mut need = self.need(own);
        let is_message = own.opcode.is_message();
        if is_message {
            let slot = usize::from(self.counts[1] < self.counts[0]);
            own.slot = slot as u8;
            need |= u8::from(self.counts[slot] >= MOST_IN_SLOT) << slot;
        }
        for slot in (0..SLOTS).filter(|slot| need >> slot & 1 != 0) {
            before.push(AppleInstruction::new(Opcode::Wait(slot as u8), None, &[]));
            self.wait_for(slot);
        }
        if is_message {
            let slot = usize::from(own.slot);
            self.counts[slot] += 1;
            if let Some(result) = own.result {
                for half in halves_of(result) {
                    self.halves[half] |= 1 << slot;
                }
            }
            if matches!(own.opcode, Opcode::StoreStack(_)) {
                self.stack_stores |= 1 << slot;
            }
        }
        true
    }
}

/// Has every instruction of `program`, whose registers are allocated, wait for what it needs.
pub(super) fn put_waits(program: &mut Program<AppleInstruction>) {
    follow(program, Board::new());
}
