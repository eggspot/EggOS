//! What a stage starts with in registers, and what it leaves there for the next one.

use super::CompileError;
use super::glue::words_for;
use super::instruction::{AdrenoInstruction, Opcode, Operand, SHARED, VECTOR};
use super::prepare::{own, preloaded_of};
use super::select::Selector;
use crate::ir::{Own, Results, Slot, Value};
use crate::machine::{Move, Register, Source};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// What a shader leaves in registers for the hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Output {
    pub slot: Slot,
    /// The register of the first component; the others follow, those left out too.
    pub register: u8,
    /// A bit for each component the shader writes.
    pub components: u8,
}

impl Selector<'_> {
    /// Moves what the hardware put in registers to where it isn't in the way.
    pub(super) fn take_preloaded(&mut self) {
        let mut moves = Vec::new();
        for (one, first) in self.prepared.places() {
            let to = self.register(one.words());
            let from = Register::fixed(VECTOR, first.into(), one.words());
            moves.push(Move {
                to,
                from: Source::Register(from),
            });
            self.preloaded.push(to);
        }
        self.moves(moves);
    }

    /// Leaves the outputs in the first registers, one slot after another, and ends the lanes.
    pub(super) fn finish(&mut self) {
        let mut slots: BTreeMap<Slot, Vec<(u8, Value)>> = BTreeMap::new();
        for ((slot, component), value) in core::mem::take(&mut self.outputs) {
            slots.entry(slot).or_default().push((component, value));
        }
        let mut moves = Vec::new();
        let mut handed = Vec::new();
        let mut next = 0;
        for (slot, parts) in slots {
            let mut output = Output {
                slot,
                register: next as u8,
                components: 0,
            };
            for &(component, value) in &parts {
                let to = Register::fixed(VECTOR, next + u16::from(component), 1);
                let word = self.read(value);
                self.move_word(&mut moves, to, word);
                handed.push(Operand::of(to));
                output.components |= 1 << component;
            }
            next += parts
                .last()
                .map_or(0, |(component, _)| u16::from(*component) + 1);
            self.places.push(output);
        }
        if next > words_for(self.prepared.lanes) {
            self.error.get_or_insert(CompileError::OutOfRegisters);
            return;
        }
        self.moves(moves);
        self.push(AdrenoInstruction::new(Opcode::End, None, &handed));
    }

    /// The operations [`super::prepare`] left for what the hardware hands a shader.
    pub(super) fn own(&mut self, results: Results, asked: &Own) {
        let result = results.first;
        let location = asked.detail as i32;
        let word = match (asked.number, &asked.arguments[..]) {
            (own::PRELOADED, _) => {
                let (place, word) = preloaded_of(asked.detail);
                Operand::of(self.preloaded[place].part(word, 1))
            }
            (own::WORKGROUP, _) => self.shared(Register::fixed(SHARED, asked.detail as u16, 1)),
            (own::LANE, _) => self.compute(Opcode::LaneNumber, &[]),
            (own::INTERPOLATE, &[second, third]) => {
                let weights = [second, third].map(|weight| self.read(weight));
                let weights = Operand::of(self.in_vector(&weights));
                let taken = self.register(1);
                let input = AdrenoInstruction::new(Opcode::Interpolate, Some(taken), &[weights]);
                self.push(input.at(location));
                Operand::of(taken)
            }
            (own::FLAT, _) => {
                let taken = self.register(1);
                let input = AdrenoInstruction::new(Opcode::Flat, Some(taken), &[]);
                self.push(input.at(location));
                Operand::of(taken)
            }
            (own::OF_LANE, &[value, index, lane]) => {
                self.of_lane(result, value, index, lane);
                return;
            }
            _ => {
                self.unsupported("an operation of another back end");
                return;
            }
        };
        self.keep_one(result, word);
    }
}
