//! What a stage starts with, and the operations that only vertices and fragments have.

use super::UserData;
use super::instruction::{
    AppleInstruction, MemoryFormat, Opcode, Operand, Part, SAMPLE_BIT, VECTOR, table,
};
use super::prepare::{Fetched, IS_LAST, Taken, own};
use super::select::Selector;
use crate::ir::{Own, Results, Stage, Value};
use crate::machine::{Move, Register, Source};
use alloc::vec::Vec;

/// The registers a vertex shader starts with, among those for values.
const VERTEX: Register = Register::fixed(VECTOR, 3, 1);
const INSTANCE: Register = Register::fixed(VECTOR, 4, 1);

impl Selector<'_> {
    /// Moves what the hardware put in registers to where it isn't in the way.
    pub(super) fn take_preloaded(&mut self) {
        if self.shader.stage != Stage::Vertex {
            return;
        }
        let moves = [VERTEX, INSTANCE].map(|from| Move {
            to: self.register(1),
            from: Source::Register(from),
        });
        self.preloaded = [Some(moves[0].to), Some(moves[1].to)];
        self.moves(moves.to_vec());
    }

    /// The whole vector a question for one of its components is about, asked for once.
    fn vector(
        &mut self,
        key: (u32, Option<Value>),
        ask: impl FnOnce(&mut Self) -> Register,
    ) -> Register {
        let known = self.inputs.iter().find(|(known, _)| *known == key);
        if let Some(&(_, register)) = known {
            return register;
        }
        let register = ask(self);
        self.inputs.push((key, register));
        register
    }

    /// What tells one vector from the others: which it is and the kind of operation, and what
    /// it is taken at.
    fn key(asked: &Own) -> (u32, Option<Value>) {
        const COMPONENT: u32 = 3;
        let which = (asked.detail & !COMPONENT) << 3 | u32::from(asked.number);
        (which, asked.arguments.first().copied())
    }

    fn input(&mut self, asked: &Own) -> Operand {
        let taken = Taken::of(asked.detail);
        let sample = match asked.arguments[..] {
            [sample] => {
                let sample = self.read(sample);
                self.in_register(sample).part(Part::Low)
            }
            _ => Operand::ZERO,
        };
        let vector = self.vector(Self::key(asked), |selector| {
            let opcode = Opcode::Interpolate {
                spot: taken.spot,
                is_perspective: taken.over.is_some(),
            };
            let result = selector.register(taken.count);
            let own = AppleInstruction::new(opcode, Some(result), &[sample]);
            let over = taken.over.unwrap_or(0);
            selector.push(own.at(taken.place.into()).with(over.into()));
            result
        });
        Operand::of(vector.part(taken.component, 1))
    }

    fn coefficient(&mut self, asked: &Own) -> Operand {
        const COEFFICIENTS: u8 = 3;
        let vector = self.vector(Self::key(asked), |selector| {
            let result = selector.register(COEFFICIENTS);
            let own = AppleInstruction::new(Opcode::Coefficients, Some(result), &[]);
            selector.push(own.at((asked.detail >> 2) as u16));
            result
        });
        Operand::of(vector.part(asked.detail as u8 & 3, 1))
    }

    /// One of the numbers a message with halves gave.
    fn half_of(vector: Register, component: u8) -> Operand {
        let part = match component % 2 {
            0 => Part::Low,
            _ => Part::High,
        };
        Operand::of(vector.part(component / 2, 1)).part(part)
    }

    fn fetch(&mut self, asked: &Own) -> Operand {
        const INDEX_LIMIT: u32 = 1 << 16;
        let fetched = Fetched::of(asked.detail);
        let is_of_halves = matches!(fetched.format, MemoryFormat::Whole8 | MemoryFormat::Whole16);
        let index = self.read(asked.arguments[0]);
        let vector = self.vector(Self::key(asked), |selector| {
            let buffer = fetched.buffer;
            let base = selector.user_address(|is_high| UserData::VertexBuffer { buffer, is_high });
            let index = match index.from {
                super::instruction::From::Bits(..INDEX_LIMIT) => index,
                _ => selector.in_register(index),
            };
            let words = match is_of_halves {
                true => fetched.count.div_ceil(2),
                false => fetched.count,
            };
            let result = selector.register(words);
            let opcode = Opcode::Load(fetched.format, 0);
            let own = AppleInstruction::new(opcode, Some(result), &[base, index]);
            let own = own.with((1 << fetched.count) - 1);
            selector.push(match is_of_halves {
                true => own.halved(),
                false => own,
            });
            result
        });
        match is_of_halves {
            true => Self::half_of(vector, fetched.component),
            false => Operand::of(vector.part(fetched.component, 1)),
        }
    }

    /// The samples in `value` as an instruction takes them.
    fn samples(&mut self, value: Value) -> Operand {
        const LAST_NUMBER: u32 = 255;
        let samples = self.read(value);
        match samples.from {
            super::instruction::From::Bits(..=LAST_NUMBER) => samples,
            _ => self.in_register(samples).part(Part::Low),
        }
    }

    fn load_tile(&mut self, asked: &Own) -> Operand {
        let place = (asked.detail >> 2) as usize;
        let component = asked.detail as u8 & 3;
        let Some(target) = self.options.targets[place] else {
            return Operand::ZERO;
        };
        let is_of_halves = target.is_of_halves() || target.format == MemoryFormat::Float16;
        let vector = self.vector(Self::key(asked), |selector| {
            let format = match target.format {
                MemoryFormat::Float16 => MemoryFormat::Whole16,
                format => format,
            };
            let opcode = Opcode::LoadTile {
                format,
                mask: (1 << target.components) - 1,
            };
            let words = match is_of_halves {
                true => target.components.div_ceil(2),
                false => target.components,
            };
            let result = selector.register(words);
            let samples = selector.own_samples();
            let own = AppleInstruction::new(opcode, Some(result), &[samples]);
            let own = own.at(target.offset);
            selector.push(match is_of_halves {
                true => own.halved(),
                false => own,
            });
            result
        });
        match is_of_halves {
            true => Self::half_of(vector, component),
            false => Operand::of(vector.part(component, 1)),
        }
    }

    fn store_tile(&mut self, asked: &Own) {
        let place = (asked.detail >> 8) as usize;
        let (Some(target), [samples, colour @ ..]) =
            (self.options.targets[place], &asked.arguments[..])
        else {
            return;
        };
        let samples = self.samples(*samples);
        let words: Vec<Operand> = colour.iter().map(|&value| self.read(value)).collect();
        let data = Operand::of(self.in_vector(&words));
        let data = match target.is_of_halves() {
            true => data.part(Part::Low),
            false => data,
        };
        let opcode = Opcode::StoreTile {
            format: target.format,
            mask: asked.detail as u8,
        };
        let own = AppleInstruction::new(opcode, None, &[data, samples]);
        self.push(own.at(target.offset));
    }

    /// The samples the shader runs for, as an instruction takes them.
    fn own_samples(&self) -> Operand {
        const ALL: Operand = Operand::word(0xFF);
        match self.is_by_sample {
            true => Operand::of(SAMPLE_BIT),
            false => ALL,
        }
    }

    /// Gives up the fragments for which `condition` holds; they go on without effect.
    pub(super) fn demote(&mut self, condition: Option<Value>) {
        let own = self.own_samples();
        let given_up = match condition {
            None => own,
            Some(condition) => {
                let samples = match self.is_by_sample {
                    true => self.logic(table::FIRST, own, Operand::ZERO),
                    false => own,
                };
                let (question, operands) = self.ask(condition);
                let chosen = self.choose(question, operands, [samples, Operand::ZERO]);
                chosen.part(Part::Low)
            }
        };
        self.push(AppleInstruction::new(
            Opcode::TestSamples,
            None,
            &[given_up, Operand::ZERO],
        ));
    }

    /// Has a fragment wait for those before it at the same pixel, where a part in their order
    /// starts.
    pub(super) fn order_fragments(&mut self, is_start: bool) {
        const EFFECTS: u8 = 0xC;
        if is_start {
            let wait = Opcode::WaitForPixels(EFFECTS);
            self.push(AppleInstruction::new(wait, None, &[]));
        }
    }

    /// The operations of the shader's own form for what only these GPUs do.
    pub(super) fn own(&mut self, results: Results, asked: &Own) {
        let word = match asked.number {
            own::SPECIAL => self.special(asked.detail as u8),
            own::NUMBERED => match self.preloaded[asked.detail as usize & 1] {
                Some(register) => Operand::of(register),
                None => Operand::ZERO,
            },
            own::INPUT => self.input(asked),
            own::COEFFICIENT => self.coefficient(asked),
            own::FETCH => self.fetch(asked),
            own::SAMPLE_BIT => Operand::of(SAMPLE_BIT),
            own::LOAD_TILE => self.load_tile(asked),
            _ => {
                self.effect(asked);
                return;
            }
        };
        self.keep_one(results.first, word);
    }

    fn effect(&mut self, asked: &Own) {
        let arguments = &asked.arguments[..];
        let own = match (asked.number, arguments) {
            (own::HAND_ON, &[value]) => {
                let value = self.read(value);
                let value = self.in_register(value);
                let is_last = asked.detail & IS_LAST != 0;
                let place = (asked.detail & !IS_LAST) as u16;
                AppleInstruction::new(Opcode::HandOn { is_last }, None, &[value]).at(place)
            }
            (own::TEST_SAMPLES, &[tested, live]) => {
                let operands = [tested, live].map(|value| self.samples(value));
                AppleInstruction::new(Opcode::TestSamples, None, &operands)
            }
            (own::WRITE_DEPTH, [samples, written @ ..]) => {
                let samples = self.samples(*samples);
                let words: Vec<Operand> = written.iter().map(|&value| self.read(value)).collect();
                let written = Operand::of(self.in_vector(&words));
                let opcode = Opcode::WriteDepth(asked.detail as u8);
                AppleInstruction::new(opcode, None, &[samples, written])
            }
            (own::WAIT_FOR_PIXELS, _) => {
                let opcode = Opcode::WaitForPixels(asked.detail as u8);
                AppleInstruction::new(opcode, None, &[])
            }
            (own::STORE_TILE, _) => {
                self.store_tile(asked);
                return;
            }
            _ => {
                self.unsupported("an operation of another back end");
                return;
            }
        };
        self.push(own);
    }
}
