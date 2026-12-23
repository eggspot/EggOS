//! What each stage starts with and hands on.

use super::Generation;
use super::instruction::{NvidiaInstruction, Opcode, Operand, Rounding, Spot, VECTOR};
use super::prepare::{input_address, input_of, own};
use super::select::Selector;
use crate::ir::{Kind, Own, Results, Shader, Slot, Stage, Width, slot};
use crate::machine::Register;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

const COLOUR_SLOTS: Slot = 8;
const COLOUR_COMPONENTS: u8 = 4;

/// The target a slot of a fragment's colours goes to; the second colour of a blend with two is
/// the hardware's next target.
const fn target_of(slot: Slot) -> Option<Slot> {
    match slot {
        0..COLOUR_SLOTS => Some(slot),
        slot::SECOND_COLOUR => Some(1),
        _ => None,
    }
}

/// The components a shader hands on, by their slots.
pub(super) struct Written(BTreeSet<(Slot, u8)>);

impl Written {
    pub(super) fn by(shader: &Shader) -> Self {
        let mut written = BTreeSet::new();
        shader.body.for_each(&mut |operation| {
            if let Kind::WriteOutput {
                slot,
                component,
                values,
                ..
            } = &operation.kind
            {
                let components = (*component..).zip(values.as_slice());
                written.extend(components.map(|(component, _)| (*slot, component)));
            }
        });
        Self(written)
    }

    pub(super) fn has(&self, slot: Slot) -> bool {
        self.0.range((slot, 0)..=(slot, u8::MAX)).next().is_some()
    }

    /// The hardware's distances that are written to clip, or to cull, a bit each.
    pub(super) fn distances(&self, is_cull: bool) -> u8 {
        const BYTES: u16 = 4;
        let first = match is_cull {
            true => slot::CULL_DISTANCE,
            false => slot::CLIP_DISTANCE,
        };
        self.0
            .range((first, 0)..=(first + 1, u8::MAX))
            .filter_map(|&(slot, component)| input_address(slot, component))
            .fold(0, |bits, address| {
                bits | 1 << ((address - super::prepare::address::DISTANCES) / BYTES)
            })
    }

    /// The colours that are written, four bits for the components of each target.
    pub(super) fn colours(&self) -> u32 {
        self.0
            .iter()
            .filter_map(|&(slot, component)| Some((target_of(slot)?, component)))
            .fold(0, |bits, (target, component)| {
                bits | 1 << (u32::from(target) * 4 + u32::from(component))
            })
    }
}

/// Takes out the colours there is no target for.
pub(super) fn drop_absent_colours(shader: &mut Shader, targets: &[bool; 8]) {
    let is_absent = |slot: Slot| slot < COLOUR_SLOTS && !targets[usize::from(slot)];
    shader.body.operations.retain(
        |operation| !matches!(&operation.kind, Kind::WriteOutput { slot, .. } if is_absent(*slot)),
    );
}

impl Selector<'_> {
    /// Hands on what the shader wrote and ends it.
    pub(super) fn finish(&mut self) {
        match self.shader.stage {
            Stage::Vertex => {
                self.finish_vertex();
                self.end(&[]);
            }
            Stage::Fragment => self.finish_fragment(),
            _ => self.end(&[]),
        }
    }

    fn finish_vertex(&mut self) {
        const VECTOR_BYTES: u16 = 16;
        let outputs = core::mem::take(&mut self.outputs);
        let mut vectors: BTreeMap<u16, [Option<Operand>; 4]> = BTreeMap::new();
        for ((slot, component), value) in outputs {
            let is_missing =
                slot == slot::SHADING_RATE && self.options.generation == Generation::Turing;
            let address = input_address(slot, component).filter(|_| !is_missing);
            let Some(address) = address else {
                self.unsupported("an output the hardware has no place for");
                return;
            };
            let word = self.read(value);
            let within = usize::from(address % VECTOR_BYTES / 4);
            vectors.entry(address / VECTOR_BYTES).or_default()[within] = Some(word);
        }
        for (vector, words) in vectors {
            self.write_attributes(vector * VECTOR_BYTES, &words);
        }
    }

    /// Writes the words of one vector that are there, as many at once as go together.
    fn write_attributes(&mut self, address: u16, words: &[Option<Operand>]) {
        let given: Option<Vec<Operand>> = words.iter().copied().collect();
        if let Some(given) = given {
            let data = Operand::of(self.in_vector(&given));
            self.push(NvidiaInstruction {
                offset: address.into(),
                ..NvidiaInstruction::new(Opcode::WriteAttribute, None, &[data])
            });
            return;
        }
        if words.len() == 1 {
            return;
        }
        let half = words.len() / 2;
        let (low, high) = words.split_at(half);
        self.write_attributes(address, low);
        self.write_attributes(address + half as u16 * 4, high);
    }

    /// Leaves the colours, then the mask and the depth, in the first registers.
    fn finish_fragment(&mut self) {
        let outputs = core::mem::take(&mut self.outputs);
        let mut targets: BTreeMap<Slot, [Operand; 4]> = BTreeMap::new();
        let mut mask = None;
        let mut depth = None;
        for ((slot, component), value) in outputs {
            let word = self.read(value);
            match slot {
                slot::SAMPLE_MASK => mask = Some(word),
                slot::FRAGMENT_DEPTH => depth = Some(word),
                _ => {
                    let target = target_of(slot).filter(|_| component < COLOUR_COMPONENTS);
                    let Some(target) = target else {
                        self.unsupported("an output the hardware has no place for");
                        return;
                    };
                    let colour = targets.entry(target).or_insert([Operand::ZERO; 4]);
                    colour[usize::from(component)] = word;
                }
            }
        }
        let mut words: Vec<Operand> = targets.into_values().flatten().collect();
        if mask.is_some() || depth.is_some() {
            words.extend([mask, depth].map(|word| word.unwrap_or(Operand::ZERO)));
        }
        let mut moves = Vec::with_capacity(words.len());
        let mut places = Vec::with_capacity(words.len());
        for (at, word) in (0..).zip(words) {
            let place = Register::fixed(VECTOR, at, 1);
            self.move_word(&mut moves, place, word);
            places.push(Operand::of(place));
        }
        self.moves(moves);
        self.end(&places);
    }

    /// An operation of this back end's own.
    pub(super) fn own(&mut self, results: Results, asked: &Own) {
        const FIRST_VERTICES: u32 = 2;
        const VERTEX_AT: u32 = 16;
        let result = results.first;
        let arguments = &asked.arguments;
        match asked.number {
            own::SYSTEM => {
                let word = self.system(asked.detail as u8);
                self.keep_one(result, word);
            }
            own::INTERPOLATE | own::INTERPOLATE_AT => {
                let (address, spot, is_constant) = input_of(asked.detail);
                let mut operands = Vec::new();
                if spot == Spot::Offset
                    && let Some(&offset) = arguments.first()
                {
                    operands.push(Operand::of(self.read_vector(offset)));
                }
                let register = self.vector_register(1);
                let opcode = Opcode::Interpolate(spot, is_constant);
                self.push(NvidiaInstruction {
                    offset: address.into(),
                    ..NvidiaInstruction::new(opcode, Some(register), &operands)
                });
                self.keep(result, register);
            }
            own::MULTIPLY_TO_ZERO => {
                let factors = [arguments[0], arguments[1]].map(|value| self.float(value));
                let product =
                    self.float_result(Opcode::FMul, Width::W32, &factors, Rounding::ToZero);
                self.keep(result, product);
            }
            own::AT_VERTEX => {
                let vertex = asked.detail >> VERTEX_AT;
                let both = self.vector_register(2);
                let opcode = Opcode::ReadVertices(vertex >= FIRST_VERTICES);
                self.push(NvidiaInstruction {
                    offset: (asked.detail & 0xFFFF) as i32,
                    ..NvidiaInstruction::new(opcode, Some(both), &[])
                });
                let which = (vertex % FIRST_VERTICES) as u8;
                self.keep(result, both.part(which, 1));
            }
            own::ATTRIBUTE => {
                let is_used = |index: &u32| {
                    let value = results.get(*index);
                    value.is_some_and(|value| self.uses[value.index()] > 0)
                };
                let last = (0..results.count).rev().find(is_used).unwrap_or(0);
                let register = self.vector_register(last as u8 + 1);
                self.push(NvidiaInstruction {
                    offset: asked.detail as i32,
                    ..NvidiaInstruction::new(Opcode::ReadAttribute, Some(register), &[])
                });
                self.keep_words(results, &Self::all_words(register));
            }
            own::PIXEL => {
                let register = self.vector_register(1);
                let opcode = Opcode::ReadPixel(asked.detail as u8);
                self.push(NvidiaInstruction::new(opcode, Some(register), &[]));
                self.keep(result, register);
            }
            own::SAMPLE_COUNT => {
                let handle = self.read(arguments[0]);
                let count = self.sample_count(handle);
                self.keep_one(result, count);
            }
            own::SAMPLE_PLACE => {
                let [handle, sample] = [arguments[0], arguments[1]].map(|value| self.read(value));
                let place = self.sample_place(handle, sample);
                self.keep_one(result, place);
            }
            _ => self.unsupported("an operation of another back end"),
        }
    }
}
