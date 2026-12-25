//! What a stage starts with in registers, and how a fragment ends.

use super::ATTRIBUTE_TABLE;
use super::instruction::{
    Condition, Data, Logic, MaliInstruction, Memory, Number, Opcode, Operand, Part, SECOND_COLOUR,
    Special, Spot, Truth, VECTOR,
};
use super::outputs::Handed;
use super::prepare::{Fetched, Taken, TakenMade, filled, own};
use super::select::Selector;
use crate::builder::Builder;
use crate::ir::{
    Alu, InputPlace, Kind, Number as Meaning, Own, Results, Shader, Slot, Stage, Varying, Width,
    slot,
};
use crate::machine::{Move, Register, Source};
use alloc::vec::Vec;

const COLOUR: Register = Register::fixed(VECTOR, 0, 4);

/// Gives up the fragments of `shader` that are beyond one of the first `count` distances.
pub(super) fn clip(shader: &mut Shader, count: u8) {
    const IN_SLOT: u8 = 4;
    if count == 0 {
        return;
    }
    let body = core::mem::take(&mut shader.body);
    let mut builder = Builder::new(core::mem::replace(shader, Shader::new(Stage::Fragment)));
    for first in (0..count).step_by(IN_SLOT.into()) {
        let in_slot = IN_SLOT.min(count - first);
        let slot = slot::CLIP_DISTANCE + Slot::from(first / IN_SLOT);
        let declared = Varying::float(slot, (1 << in_slot) - 1);
        builder.shader_mut().inputs.push(declared);
        for component in 0..in_slot {
            let read = Kind::ReadInput {
                slot,
                component,
                index: None,
                vertex: None,
                place: InputPlace::Declared,
            };
            let distance = builder.one(read, Width::W32);
            let zero = builder.float(0.0, Width::W32);
            let is_beyond = builder.alu(Alu::FLess, &[distance, zero]);
            builder.effect(Kind::Demote(Some(is_beyond)));
        }
    }
    *shader = builder.finish();
    shader.body.operations.pop();
    shader.body.operations.extend(body.operations);
}

impl Selector<'_> {
    /// Moves what the hardware put in registers to where it isn't in the way.
    pub(super) fn take_preloaded(&mut self) {
        let mut moves = Vec::new();
        for register in 0..16u16 {
            if self.filled >> register & 1 == 0 {
                continue;
            }
            let to = self.register(1);
            let from = Register::fixed(VECTOR, self.upper(register), 1);
            moves.push(Move {
                to,
                from: Source::Register(from),
            });
            self.preloaded[usize::from(register)] = Some(to);
        }
        self.moves(moves);
    }

    fn filled_word(&mut self, register: u8) -> Operand {
        match self.preloaded[usize::from(register)] {
            Some(register) => Operand::of(register),
            None => {
                self.unsupported("a register nothing was put in");
                Operand::ZERO
            }
        }
    }

    /// The whole vector a question for one of its components is about, asked for once.
    fn vector(
        &mut self,
        key: u32,
        is_kept: bool,
        ask: impl FnOnce(&mut Self) -> Register,
    ) -> Register {
        let known = self.inputs.iter().find(|(known, _)| *known == key);
        if let Some(&(_, register)) = known.filter(|_| is_kept) {
            return register;
        }
        let register = ask(self);
        if is_kept {
            self.inputs.push((key, register));
        }
        register
    }

    /// What tells one vector from the others: which it is, and the kind of operation.
    const fn key(number: u16, detail: u32) -> u32 {
        const COMPONENT: u32 = 3;
        (detail & !COMPONENT) << 2 | number as u32 & 3
    }

    fn input(&mut self, asked: &Own) -> Operand {
        let taken = Taken::of(asked.detail);
        let place = match asked.arguments[..] {
            [place] => self.read(place),
            _ => Operand::ZERO,
        };
        let is_kept = taken.spot != Spot::Given;
        let key = Self::key(asked.number, asked.detail);
        let vector = self.vector(key, is_kept, |selector| {
            let opcode = Opcode::Input {
                is_flat: taken.is_flat,
                spot: taken.spot,
            };
            let result = selector.register(taken.count);
            let own = MaliInstruction::new(opcode, Some(result), &[place]);
            selector.emit(own.at(taken.offset as i32));
            result
        });
        Operand::of(vector.part(taken.component, 1))
    }

    fn made(&mut self, asked: &Own) -> Operand {
        let taken = TakenMade::of(asked.detail);
        let count = match taken.made {
            super::instruction::Made::PlaceInPoint => 2,
            _ => 1,
        };
        let place = match asked.arguments[..] {
            [place] => self.read(place),
            _ => Operand::ZERO,
        };
        let is_kept = taken.spot != Spot::Given;
        let key = Self::key(asked.number, asked.detail);
        let vector = self.vector(key, is_kept, |selector| {
            let opcode = Opcode::MadeInput(taken.made, taken.spot);
            selector.compute_several(opcode, &[place], count)
        });
        Operand::of(vector.part(taken.component, 1))
    }

    fn attribute(&mut self, asked: &Own) -> Operand {
        const NAMED: u8 = 16;
        let fetched = Fetched::of(asked.detail);
        let mut from: Vec<Operand> = asked.arguments.iter().map(|&one| self.read(one)).collect();
        let key = Self::key(asked.number, asked.detail);
        let vector = self.vector(key, true, |selector| {
            let place = (fetched.place < NAMED).then_some(fetched.place);
            if place.is_none() {
                const INDEX_BITS: u32 = 24;
                let table = u32::from(ATTRIBUTE_TABLE) << INDEX_BITS;
                from.push(Operand::word(table | u32::from(fetched.place)));
            }
            selector.compute_several(Opcode::Attribute(place), &from, fetched.count)
        });
        Operand::of(vector.part(fetched.component, 1))
    }

    /// Writes what a vertex hands on: whole words, or one small value.
    fn hand_on(&mut self, asked: &Own) {
        let [address, values @ ..] = &asked.arguments[..] else {
            return;
        };
        let handed = Handed::of(asked.detail);
        let memory = match handed.is_varying {
            true => Memory::Varying,
            false => Memory::Placing,
        };
        let address = self.read_wide(*address);
        let data = match self.width(values[0]) {
            Width::W8 => Data::Byte,
            Width::W16 => Data::Half,
            _ => Data::Words,
        };
        let words: Vec<Operand> = values.iter().map(|&value| self.read(value)).collect();
        let words = self.in_vector(&words);
        let opcode = Opcode::Store(memory, data);
        let own = MaliInstruction::new(opcode, None, &[address]);
        self.push(own.at(handed.offset as i32).handing(words));
    }

    /// The operations [`super::prepare`] left for what the hardware hands a shader.
    pub(super) fn own(&mut self, results: Results, asked: &Own) {
        let word = match asked.number {
            own::PRELOADED => self.filled_word(asked.detail as u8),
            own::LANE => self.own_lane(),
            own::INPUT => self.input(asked),
            own::MADE => self.made(asked),
            own::ATTRIBUTE => self.attribute(asked),
            own::OUTPUTS => {
                let outputs = Operand::special(Special::Outputs);
                self.compute(Opcode::Move, &[outputs])
            }
            own::OUTPUT_ADDRESS => {
                let place = self.read(asked.arguments[0]);
                let opcode = Opcode::OutputAddress(asked.detail as u8);
                let address = self.compute_several(opcode, &[place], 2);
                self.keep_words(results, &Self::all_words(address));
                return;
            }
            own::HAND_ON => {
                self.hand_on(asked);
                return;
            }
            _ => {
                self.unsupported("an operation of another back end");
                return;
            }
        };
        self.keep_one(results.first, word);
    }

    /// What the numbers of a colour are.
    fn meaning_of(&self, slot: Slot) -> Meaning {
        let outputs = &self.shader.outputs;
        match outputs.iter().find(|varying| varying.slot == slot) {
            Some(varying) if !varying.float && varying.signed => Meaning::Signed,
            Some(varying) if !varying.float => Meaning::Unsigned,
            _ => Meaning::Float,
        }
    }

    fn colour(&mut self, slot: Slot) -> Option<Vec<Operand>> {
        let parts = [0, 1, 2, 3].map(|part| self.outputs.get(&(slot, part)).copied());
        parts.iter().any(Option::is_some).then(|| {
            parts
                .iter()
                .map(|part| match part {
                    Some(value) => self.read(*value),
                    None => Operand::ZERO,
                })
                .collect()
        })
    }

    fn single_output(&mut self, slot: Slot) -> Option<Operand> {
        let value = self.outputs.get(&(slot, 0)).copied()?;
        Some(self.read(value))
    }

    /// Takes the samples a fragment has left through the hardware's tests and blends its
    /// colours.
    pub(super) fn end_fragment(&mut self) {
        const TARGETS: Slot = 8;
        const ALPHA: u8 = 3;
        let colours: Vec<(Slot, Vec<Operand>)> = (0..TARGETS)
            .filter_map(|slot| Some((slot, self.colour(slot)?)))
            .collect();
        let second = self.colour(slot::SECOND_COLOUR);
        let depth = self.single_output(slot::FRAGMENT_DEPTH);
        let stencil = self.single_output(slot::FRAGMENT_STENCIL);
        let mut coverage = self.filled_word(filled::COVERAGE);
        if let Some(mask) = self.single_output(slot::SAMPLE_MASK) {
            coverage = self.logic(Logic::And, coverage, mask);
        }
        let alpha = match self.outputs.get(&(0, ALPHA)).copied() {
            Some(alpha) if self.meaning_of(0) == Meaning::Float => self.read(alpha),
            _ => Operand::float(1.0),
        };
        let covered = Register::fixed(VECTOR, self.upper(filled::COVERAGE.into()), 1);
        let operands = [coverage, alpha, Operand::special(Special::CoverageTest)];
        self.emit(MaliInstruction::new(
            Opcode::TestCoverage,
            Some(covered),
            &operands,
        ));
        if self.generation.runs_uncovered() {
            self.give_up_uncovered(covered);
        }
        let has_late_tests = !self.shader.execution.early_tests;
        if has_late_tests && (depth.is_some() || stencil.is_some()) {
            let opcode = Opcode::WriteDepth {
                has_depth: depth.is_some(),
                has_stencil: stencil.is_some(),
            };
            let [depth, stencil] = [depth, stencil].map(|word| word.unwrap_or(Operand::ZERO));
            let operands = [depth, stencil, Operand::of(covered)];
            self.emit(MaliInstruction::new(opcode, Some(covered), &operands));
        }
        self.blend(&colours, second, covered);
    }

    /// Ends the fragments none of whose samples are covered any more.
    fn give_up_uncovered(&mut self, covered: Register) {
        let covered = Operand::of(covered).part(Part::Low);
        let operands = [covered, Operand::ZERO];
        let is_none = self.truth(Number::Unsigned, Condition::Equal, operands, Truth::AllOnes);
        let opcode = Opcode::GiveUp(Condition::NotEqual);
        self.emit(MaliInstruction::new(
            opcode,
            None,
            &[is_none, Operand::ZERO],
        ));
    }

    fn blend(
        &mut self,
        colours: &[(Slot, Vec<Operand>)],
        second: Option<Vec<Operand>>,
        covered: Register,
    ) {
        let mut kept = alloc::vec![Operand::of(covered)];
        if self.samples > 1 && !colours.is_empty() {
            let sample = Register::fixed(VECTOR, self.upper(filled::SAMPLE.into()), 1);
            let word = self.filled_word(filled::SAMPLE);
            self.fill(sample, &[word]);
            kept.push(Operand::of(sample));
        }
        let back = Register::fixed(VECTOR, self.upper(0), 1);
        let last = colours.len().saturating_sub(1);
        for (place, (slot, words)) in colours.iter().enumerate() {
            let mut moves = Vec::new();
            for (part, &word) in (0..).zip(words) {
                self.move_word(&mut moves, COLOUR.part(part, 1), word);
            }
            let mut operands = kept.clone();
            if let Some(second) = second.as_ref().filter(|_| *slot == 0) {
                for (part, &word) in (0..).zip(second) {
                    self.move_word(&mut moves, SECOND_COLOUR.part(part, 1), word);
                }
                operands.push(Operand::of(SECOND_COLOUR));
            }
            self.moves(moves);
            let opcode = Opcode::Blend {
                target: *slot as u8,
                number: self.meaning_of(*slot),
                is_last: place == last,
            };
            self.push(MaliInstruction::new(opcode, Some(back), &operands).handing(COLOUR));
        }
    }
}
