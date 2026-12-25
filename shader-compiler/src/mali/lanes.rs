//! What lanes do together: votes, exchanges, sums over all of them, and barriers.

use super::LANES;
use super::instruction::{
    After, Condition, From, Logic, MaliInstruction, Missing, Number, Opcode, Operand, Part,
    Partner, Special, Truth, Two,
};
use super::select::Selector;
use crate::evaluate::identity;
use crate::ir::{
    Alu, Combine, Derivative, Ordered, Results, Scope, Stage, SubgroupOperation, Value, Width,
};
use alloc::vec::Vec;

const ALL_ONES: Operand = Operand::word(u32::MAX);
/// The logarithm of how many lanes run together, and of how many a quad has.
const ALL_LANES: u8 = LANES.trailing_zeros() as u8;
const QUAD: u8 = 2;

/// Whether sums over the lanes before are made here, not written out in the shared form.
pub(super) const fn has_scan(_combine: Combine, width: Width) -> bool {
    matches!(width, Width::W32)
}

/// What a lane that doesn't run gives a sum.
const fn nothing_of(combine: Combine) -> Missing {
    match combine {
        Combine::IMul => Missing::One,
        Combine::FMul => Missing::FloatOne,
        Combine::UMin | Combine::And => Missing::AllOnes,
        Combine::SMin => Missing::MostSigned,
        Combine::SMax => Missing::LeastSigned,
        Combine::FMin => Missing::Infinity,
        Combine::FMax => Missing::MinusInfinity,
        Combine::IAdd | Combine::FAdd | Combine::UMax | Combine::Or | Combine::Xor => Missing::Zero,
    }
}

impl Selector<'_> {
    /// `word` of another lane among those whose numbers differ in the last `order` bits only.
    fn shuffled(
        &mut self,
        word: Operand,
        (partner, lane): (Partner, Operand),
        missing: Missing,
        order: u8,
    ) -> Operand {
        let word = self.in_register(word);
        let lane = match lane.part {
            Part::Byte(_) => lane,
            _ => lane.part(Part::Byte(0)),
        };
        let opcode = Opcode::Shuffle {
            partner,
            missing,
            order,
        };
        self.compute(opcode, &[word, lane])
    }

    /// `word` of the lane with this number, the same one for all.
    fn of_lane(&mut self, word: Operand, lane: Operand) -> Operand {
        self.shuffled(word, (Partner::Named, lane), Missing::Zero, ALL_LANES)
    }

    /// `value` of another lane.
    fn exchange(&mut self, result: Value, value: Value, partner: (Partner, Operand), order: u8) {
        let words: Vec<Operand> = self
            .words(value)
            .into_iter()
            .map(|word| self.shuffled(word, partner, Missing::Zero, order))
            .collect();
        self.keep_all(result, &words);
    }

    /// A bit for each lane for which `word` isn't zero.
    fn ballot(&mut self, word: Operand) -> Operand {
        let truth = match word.from {
            From::Bits(0) => Operand::ZERO,
            From::Bits(_) => ALL_ONES,
            _ => {
                let operands = [word, Operand::ZERO];
                self.truth(
                    Number::Unsigned,
                    Condition::NotEqual,
                    operands,
                    Truth::AllOnes,
                )
            }
        };
        let truth = self.in_register(truth);
        self.compute(Opcode::Ballot, &[truth])
    }

    /// The number of the first lane that runs.
    fn first_lane(&mut self) -> Operand {
        let running = self.ballot(ALL_ONES);
        self.lowest(running)
    }

    pub(super) fn own_lane(&mut self) -> Operand {
        self.compute(Opcode::Move, &[Operand::special(Special::Lane)])
    }

    /// Runs `body` once for each different set of `words`, with those of the lanes that take
    /// part.
    pub(super) fn for_each_alike(
        &mut self,
        words: &[Operand],
        body: impl FnOnce(&mut Self, &[Operand]),
    ) {
        let known = self.known_loads();
        let head = self.start_round();
        let first = self.first_lane();
        let firsts: Vec<Operand> = words
            .iter()
            .map(|&word| self.of_lane(word, first))
            .collect();
        let mut is_alike = Operand::word(1);
        for (at, (&own, &first)) in words.iter().zip(&firsts).enumerate() {
            let is_same = self.compare(Number::Unsigned, Condition::Equal, own, first);
            is_alike = match at {
                0 => is_same,
                _ => self.logic(Logic::And, is_alike, is_same),
            };
        }
        let [others, end] = [(); 2].map(|()| self.mark_ahead());
        self.part(is_alike, true, others);
        body(self, &firsts);
        self.jump(end);
        self.begin(others);
        self.finish_round(head);
        self.begin(end);
        self.forget_loads(known);
    }

    /// `value` of the lane that each lane names itself.
    fn of_differing_lane(&mut self, value: Value, index: Value) -> Vec<Operand> {
        let wanted = self.read(index);
        let is_wanted = Opcode::Choose(Number::Unsigned, Condition::Equal);
        self.words(value)
            .into_iter()
            .map(|word| {
                let mut found = Operand::ZERO;
                for lane in 0..LANES {
                    let one = self.of_lane(word, Operand::count(lane));
                    let number = Operand::word(lane.into());
                    found = self.compute(is_wanted, &[wanted, number, one, found]);
                }
                found
            })
            .collect()
    }

    /// The words of all lanes, or of a cluster, combined.
    fn reduced(&mut self, combine: Combine, word: Operand, cluster: u32) -> Operand {
        let missing = nothing_of(combine);
        if cluster == 0 || cluster >= u32::from(LANES) {
            let mut total = Operand::ZERO;
            for lane in 0..LANES {
                let named = (Partner::Named, Operand::count(lane));
                let one = self.shuffled(word, named, missing, ALL_LANES);
                total = match lane {
                    0 => one,
                    _ => self.combined(combine, total, one),
                };
            }
            return total;
        }
        let order = cluster.ilog2() as u8;
        let mut total = word;
        for apart in 1..1u8 << order {
            let partner = (Partner::Apart, Operand::count(apart));
            let one = self.shuffled(word, partner, missing, order);
            total = self.combined(combine, total, one);
        }
        total
    }

    /// The words of the lanes before each combined, with its own or without.
    fn scanned(&mut self, combine: Combine, word: Operand, has_own: bool) -> Operand {
        let nothing = Operand::word(identity(combine, Width::W32) as u32);
        let nothing = self.in_register(nothing);
        let lane = self.own_lane();
        let is_before = Opcode::Choose(Number::Unsigned, Condition::Less);
        let mut total = nothing;
        for before in 0..LANES - 1 {
            let one = self.of_lane(word, Operand::count(before));
            let number = Operand::word(before.into());
            let one = self.compute(is_before, &[number, lane, one, nothing]);
            total = match before {
                0 => one,
                _ => self.combined(combine, total, one),
            };
        }
        match has_own {
            true => self.combined(combine, total, word),
            false => total,
        }
    }

    /// Whether `value` is the same in all lanes that run.
    fn is_same_in_all(&mut self, value: Value) -> Operand {
        let width = self.width(value);
        let first = self.first_lane();
        let mut differing = Operand::ZERO;
        for (at, word) in self.words(value).into_iter().enumerate() {
            let word = self.filled(word, width, false);
            let other = self.of_lane(word, first);
            let own = self.logic(Logic::Xor, word, other);
            differing = match at {
                0 => own,
                _ => self.logic(Logic::Or, differing, own),
            };
        }
        self.holds_for_none(differing)
    }

    /// 1 where `word` is zero in all lanes that run.
    fn holds_for_none(&mut self, word: Operand) -> Operand {
        let ballot = self.ballot(word);
        self.compare(Number::Unsigned, Condition::Equal, ballot, Operand::ZERO)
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
            let first = self.first_lane();
            let lane = self.own_lane();
            let is_first = self.compare(Number::Unsigned, Condition::Equal, lane, first);
            self.keep_one(result, is_first);
            return;
        };
        let answer = match operation {
            SubgroupOperation::Any => {
                let word = self.read(value);
                let ballot = self.ballot(word);
                self.compare(Number::Unsigned, Condition::NotEqual, ballot, Operand::ZERO)
            }
            SubgroupOperation::All => {
                let word = self.read(value);
                let missing = self.compare(Number::Unsigned, Condition::Equal, word, Operand::ZERO);
                self.holds_for_none(missing)
            }
            SubgroupOperation::Elect | SubgroupOperation::AllEqual => self.is_same_in_all(value),
            SubgroupOperation::BroadcastFirst => {
                let first = self.first_lane();
                self.exchange(result, value, (Partner::Named, first), ALL_LANES);
                return;
            }
            SubgroupOperation::Read | SubgroupOperation::QuadRead => {
                let Some(index) = index else {
                    self.unsupported("a lane without a number");
                    return;
                };
                let order = match operation {
                    SubgroupOperation::QuadRead => QUAD,
                    _ => ALL_LANES,
                };
                if order == ALL_LANES && self.divergence.differs(index) {
                    let words = self.of_differing_lane(value, index);
                    self.keep_all(result, &words);
                    return;
                }
                let lane = match self.known[index.index()] {
                    Some(lane) => Operand::count(lane as u8 % LANES),
                    None => self.read(index),
                };
                self.exchange(result, value, (Partner::Named, lane), order);
                return;
            }
            SubgroupOperation::Ballot => {
                let word = self.read(value);
                let ballot = self.ballot(word);
                let mut words = alloc::vec![Operand::ZERO; results.count as usize];
                words[0] = ballot;
                self.keep_words(results, &words);
                return;
            }
            SubgroupOperation::QuadSwapHorizontal
            | SubgroupOperation::QuadSwapVertical
            | SubgroupOperation::QuadSwapDiagonal => {
                let apart = Operand::count(match operation {
                    SubgroupOperation::QuadSwapHorizontal => 1,
                    SubgroupOperation::QuadSwapVertical => 2,
                    _ => 3,
                });
                self.exchange(result, value, (Partner::Apart, apart), QUAD);
                return;
            }
            SubgroupOperation::Reduce(combine) => {
                let word = self.read(value);
                self.reduced(combine, word, cluster)
            }
            SubgroupOperation::InclusiveScan(combine) => {
                let word = self.read(value);
                self.scanned(combine, word, true)
            }
            SubgroupOperation::ExclusiveScan(combine) => {
                let word = self.read(value);
                self.scanned(combine, word, false)
            }
        };
        self.keep_one(result, answer);
    }

    /// How a float changes across or down a quad: from its first lane, or from each lane's
    /// neighbour.
    pub(super) fn derivative(&mut self, result: Value, derivative: Derivative, value: Value) {
        let step = if derivative.vertical { 2 } else { 1 };
        let word = self.whole_float(value);
        let word = self.in_register(word);
        let difference = |selector: &mut Self, from: Operand, to: Operand| {
            selector.two(Two::Add, Number::Float, to, from.negated())
        };
        let changed = match derivative.fine {
            false => {
                let [from, to] = [0, step].map(|lane| {
                    let named = (Partner::Named, Operand::count(lane));
                    self.shuffled(word, named, Missing::Zero, QUAD)
                });
                difference(self, from, to)
            }
            true => {
                let beside = (Partner::Apart, Operand::count(step));
                let other = self.shuffled(word, beside, Missing::Zero, QUAD);
                let [ahead, back] =
                    [(word, other), (other, word)].map(|(from, to)| difference(self, from, to));
                let lane = self.own_lane();
                let is_last = self.logic(Logic::And, lane, Operand::word(step.into()));
                self.select(is_last, back, ahead)
            }
        };
        let changed = match self.width(value) {
            Width::W16 => self.narrowed(changed),
            _ => changed,
        };
        self.keep_one(result, changed);
    }

    /// Gives up the fragments for which `condition` holds; they go on without effect.
    pub(super) fn demote(&mut self, condition: Option<Value>) {
        const ZEROS: [Operand; 2] = [Operand::ZERO; 2];
        let (asked, operands) = match condition {
            None => (Condition::Equal, ZEROS),
            Some(value) => self.floats_asked(value).unwrap_or_else(|| {
                let (word, is_contrary) = self.ask(value);
                let condition = match is_contrary {
                    true => Condition::Equal,
                    false => Condition::NotEqual,
                };
                let operands = [word, Operand::ZERO];
                let truth = self.truth(Number::Unsigned, condition, operands, Truth::AllOnes);
                (Condition::NotEqual, [truth, Operand::ZERO])
            }),
        };
        self.emit(MaliInstruction::new(Opcode::GiveUp(asked), None, &operands));
    }

    /// The comparison of floats that `value` is.
    fn floats_asked(&mut self, value: Value) -> Option<(Condition, [Operand; 2])> {
        let maker = self.makers[value.index()]?;
        let is_float = matches!(
            maker.alu,
            Alu::FLess | Alu::FLessEqual | Alu::FEqual | Alu::FNotEqual
        );
        if !is_float || self.known[value.index()].is_some() {
            return None;
        }
        let (_, condition, operands) = self.question(maker.alu, maker.arguments.as_slice())?;
        Some((condition, operands))
    }

    pub(super) fn barrier(&mut self, execution: Option<Scope>, memory: Scope, ordered: Ordered) {
        let is_compute = self.shader.stage == Stage::Compute;
        let size: u32 = self.shader.execution.workgroup.iter().product();
        let has_more_warps = is_compute && size > u32::from(LANES);
        if has_more_warps && execution.is_some_and(|scope| scope > Scope::Subgroup) {
            self.push(MaliInstruction::new(Opcode::MeetWorkgroup, None, &[]));
            return;
        }
        let is_any = ordered.buffers || ordered.images || ordered.shared || ordered.outputs;
        if memory > Scope::Invocation && is_any {
            self.push(MaliInstruction::pause(After::WaitForAll));
        }
    }
}
