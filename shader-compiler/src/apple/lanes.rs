//! What lanes do together: votes, exchanges, sums over all of them, and barriers.

use super::LANES;
use super::instruction::{
    AppleInstruction, BitFunction, Combination, From, Opcode, Operand, Part, Question, Relation,
    SHUFFLED_LANE, fence, special, table,
};
use super::select::Selector;
use crate::evaluate::identity;
use crate::ir::{
    Combine, Kind, Ordered, Results, SampleKind, Scope, Stage, SubgroupOperation, Value, Width,
};
use alloc::vec::Vec;

const QUAD: u32 = 4;
const IS_NOT_ZERO: Question = Question::is(Relation::Equal).inverted();

/// Whether sums over the lanes are made here, not written out in the shared form.
pub(super) const fn has_scan(combine: Combine, width: Width) -> bool {
    matches!(width, Width::W32) && !matches!(combine, Combine::IMul | Combine::FMin | Combine::FMax)
}

const fn combination_of(combine: Combine) -> Combination {
    match combine {
        Combine::FAdd => Combination::FloatAdd,
        Combine::FMul => Combination::FloatMultiply,
        Combine::UMin => Combination::Least,
        Combine::SMin => Combination::LeastSigned,
        Combine::UMax => Combination::Most,
        Combine::SMax => Combination::MostSigned,
        Combine::And => Combination::And,
        Combine::Or => Combination::Or,
        Combine::Xor => Combination::Xor,
        Combine::IAdd | Combine::IMul | Combine::FMin | Combine::FMax => Combination::Add,
    }
}

impl Selector<'_> {
    pub(super) fn special(&mut self, number: u8) -> Operand {
        self.compute(Opcode::Special(number), &[])
    }

    /// A bit for each running lane for which `value` holds.
    fn ballot_of(&mut self, value: Value) -> Operand {
        let (question, operands) = self.ask(value);
        self.compute(Opcode::Ballot(question), &operands)
    }

    /// A bit for each running lane for which `word` isn't zero.
    fn ballot(&mut self, word: Operand) -> Operand {
        self.compute(Opcode::Ballot(IS_NOT_ZERO), &[word, Operand::ZERO])
    }

    fn first_lane(&mut self) -> Operand {
        let running = self.ballot(Operand::word(1));
        self.lowest(running)
    }

    /// `words` of the lane that `lane` names, the same one for all, or in all quads.
    fn of_lane(&mut self, words: &[Operand], lane: Operand, is_quad: bool) -> Vec<Operand> {
        let shuffle = Opcode::Shuffle {
            is_quad,
            is_apart: false,
        };
        if let From::Bits(_) = lane.from {
            return self.shuffled(words, shuffle, lane);
        }
        let set = Opcode::Logic(table::FIRST);
        let operands = [lane.part(Part::Low), Operand::ZERO];
        self.emit(AppleInstruction::new(set, Some(SHUFFLED_LANE), &operands));
        let found = self.shuffled(words, shuffle, Operand::of(SHUFFLED_LANE));
        let clear = AppleInstruction::new(Opcode::MoveImmediate, Some(SHUFFLED_LANE), &[]);
        self.push(clear);
        found
    }

    fn shuffled(&mut self, words: &[Operand], shuffle: Opcode, lane: Operand) -> Vec<Operand> {
        words
            .iter()
            .map(|&word| {
                let word = self.in_register(word);
                let result = self.register(1);
                self.push(AppleInstruction::new(shuffle, Some(result), &[word, lane]));
                Operand::of(result)
            })
            .collect()
    }

    /// `value` of the lane that each lane names itself. The hardware takes one lane of a quad
    /// for each quad, so the four of the one that is named are looked at one after another.
    fn of_differing_lane(&mut self, value: Value, index: Value) -> Vec<Operand> {
        const FIRST_OF_QUADS: Operand = Operand::word(0x1C);
        let equal = Question::is(Relation::Equal);
        let wanted = self.read(index);
        let first = self.logic(table::AND, wanted, FIRST_OF_QUADS);
        let words = self.words(value);
        let mut found = alloc::vec![Operand::ZERO; words.len()];
        for at in 0..QUAD {
            let lane = self.add(first, Operand::word(at));
            let taken = self.of_lane(&words, lane, false);
            found = found
                .iter()
                .zip(taken)
                .map(|(&found, taken)| self.choose(equal, [wanted, lane], [taken, found]))
                .collect();
        }
        found
    }

    fn combine(
        &mut self,
        combine: Combine,
        word: Operand,
        is_quad: bool,
        is_before: bool,
    ) -> Operand {
        let word = self.in_register(word);
        let opcode = Opcode::Combine {
            combination: combination_of(combine),
            is_quad,
            is_before,
        };
        self.compute(opcode, &[word])
    }

    /// The words of a cluster combined, where the hardware has no such.
    fn combined_by_exchange(&mut self, combine: Combine, word: Operand, cluster: u32) -> Operand {
        let nothing = Operand::word(identity(combine, Width::W32) as u32);
        let running = self.ballot(Operand::word(1));
        let own = self.special(special::LANE);
        let mut total = word;
        for apart in 1..cluster {
            let shuffle = Opcode::Shuffle {
                is_quad: false,
                is_apart: true,
            };
            let other = self.shuffled(&[word], shuffle, Operand::word(apart))[0];
            let number = self.logic(table::XOR, own, Operand::word(apart));
            let is_there = self.field(running, number, 1);
            let other = self.choose(IS_NOT_ZERO, [is_there, Operand::ZERO], [other, nothing]);
            total = self.combined(combine, total, other);
        }
        total
    }

    fn reduced(&mut self, combine: Combine, word: Operand, cluster: u32) -> Operand {
        match cluster {
            1 => word,
            QUAD => self.combine(combine, word, true, false),
            0 => self.combine(combine, word, false, false),
            cluster if cluster >= u32::from(LANES) => self.combine(combine, word, false, false),
            cluster => self.combined_by_exchange(combine, word, cluster),
        }
    }

    /// 1 where `word` is zero in all lanes that run.
    fn holds_for_none(&mut self, word: Operand) -> Operand {
        let ballot = self.ballot(word);
        self.answer(Question::is(Relation::Equal), [ballot, Operand::ZERO])
    }

    /// Whether `value` is the same in all lanes that run.
    fn is_same_in_all(&mut self, value: Value) -> Operand {
        let width = self.width(value);
        let running = self.ballot(Operand::word(1));
        let last = self.bits(BitFunction::Highest, running);
        let own: Vec<Operand> = self
            .words(value)
            .into_iter()
            .map(|word| self.filled(word, width, false))
            .collect();
        let others = self.of_lane(&own, last, false);
        let mut differing = Operand::ZERO;
        for (at, (&own, other)) in own.iter().zip(others).enumerate() {
            let parts = self.logic(table::XOR, own, other);
            differing = match at {
                0 => parts,
                _ => self.logic(table::OR, differing, parts),
            };
        }
        self.holds_for_none(differing)
    }

    pub(super) fn subgroup(
        &mut self,
        results: Results,
        operation: SubgroupOperation,
        value: Option<Value>,
        index: Option<Value>,
        cluster: u32,
    ) {
        let result = results.first;
        let (Some(value), false) = (value, operation == SubgroupOperation::Elect) else {
            let before = self.special(special::LANES_BEFORE);
            let is_first = Question::is(Relation::Equal);
            let is_first = self.answer(is_first, [before, Operand::ZERO]);
            self.keep_one(result, is_first);
            return;
        };
        let answer = match operation {
            SubgroupOperation::Any => {
                let ballot = self.ballot_of(value);
                self.answer(IS_NOT_ZERO, [ballot, Operand::ZERO])
            }
            SubgroupOperation::All => {
                let (question, operands) = self.ask(value);
                let ballot = self.compute(Opcode::Ballot(question.inverted()), &operands);
                self.answer(IS_NOT_ZERO.inverted(), [ballot, Operand::ZERO])
            }
            SubgroupOperation::Elect | SubgroupOperation::AllEqual => self.is_same_in_all(value),
            SubgroupOperation::BroadcastFirst => {
                let first = self.first_lane();
                let words = self.words(value);
                let words = self.of_lane(&words, first, false);
                self.keep_all(result, &words);
                return;
            }
            SubgroupOperation::Read | SubgroupOperation::QuadRead => {
                let Some(index) = index else {
                    self.unsupported("a lane without a number");
                    return;
                };
                let is_quad = operation == SubgroupOperation::QuadRead;
                let words = match self.divergence.differs(index) && !is_quad {
                    true => self.of_differing_lane(value, index),
                    false => {
                        let lanes = if is_quad { QUAD } else { LANES.into() };
                        let lane = match self.known[index.index()] {
                            Some(lane) => Operand::word(lane as u32 % lanes),
                            None => self.read(index),
                        };
                        let words = self.words(value);
                        self.of_lane(&words, lane, is_quad)
                    }
                };
                self.keep_all(result, &words);
                return;
            }
            SubgroupOperation::Ballot => {
                let ballot = self.ballot_of(value);
                let mut words = alloc::vec![Operand::ZERO; results.count as usize];
                words[0] = ballot;
                self.keep_words(results, &words);
                return;
            }
            SubgroupOperation::QuadSwapHorizontal
            | SubgroupOperation::QuadSwapVertical
            | SubgroupOperation::QuadSwapDiagonal => {
                let apart = Operand::word(match operation {
                    SubgroupOperation::QuadSwapHorizontal => 1,
                    SubgroupOperation::QuadSwapVertical => 2,
                    _ => 3,
                });
                let shuffle = Opcode::Shuffle {
                    is_quad: true,
                    is_apart: true,
                };
                let words = self.words(value);
                let words = self.shuffled(&words, shuffle, apart);
                self.keep_all(result, &words);
                return;
            }
            SubgroupOperation::Reduce(combine) => {
                let word = self.read(value);
                self.reduced(combine, word, cluster)
            }
            SubgroupOperation::InclusiveScan(combine) => {
                let word = self.read(value);
                let before = self.combine(combine, word, false, true);
                self.combined(combine, before, word)
            }
            SubgroupOperation::ExclusiveScan(combine) => {
                let word = self.read(value);
                self.combine(combine, word, false, true)
            }
        };
        self.keep_one(result, answer);
    }

    /// Whether the shader reads single texels, which it may have written.
    pub(super) fn reads_texels(&self) -> bool {
        let mut reads = false;
        self.shader.body.for_each(&mut |operation| {
            reads |= match &operation.kind {
                Kind::ReadImage(_) => true,
                Kind::Sample(sample) => sample.kind == SampleKind::Fetch,
                _ => false,
            };
        });
        reads
    }

    pub(super) fn fence(&mut self, kinds: &[super::instruction::Fence]) {
        for &kind in kinds {
            self.push(AppleInstruction::new(Opcode::Fence(kind), None, &[]));
        }
    }

    pub(super) fn barrier(&mut self, execution: Option<Scope>, memory: Scope, ordered: Ordered) {
        let is_compute = self.shader.stage == Stage::Compute;
        let reaches_out = memory > Scope::Invocation;
        let is_global = ordered.buffers || ordered.images || ordered.outputs;
        if reaches_out && is_global {
            self.fence(&[fence::MEMORY]);
            if matches!(memory, Scope::QueueFamily | Scope::Device) {
                self.fence(&fence::DEVICE);
            }
        }
        let has_images = reaches_out && ordered.images;
        let (before, after) = fence::IMAGES.split_at(2);
        if has_images {
            self.fence(before);
        }
        if is_compute && execution.is_some_and(|scope| scope > Scope::Subgroup) {
            self.push(AppleInstruction::new(Opcode::MeetWorkgroup, None, &[]));
        }
        if has_images {
            self.fence(after);
        }
    }
}
