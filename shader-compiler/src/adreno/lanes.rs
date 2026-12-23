//! What lanes do together: votes, exchanges, sums over all of them, and barriers. The lanes at
//! the lowest place of the program run first, so what one lane leaves in a shared register
//! before the others go on is there for them.

use super::Generation;
use super::instruction::{
    AdrenoInstruction, CONDITION, Compared, Condition, Opcode, Operand, Partner, SHARED, Two,
    Voters, fence,
};
use super::prepare::own;
use super::select::{Held, Selector, words_of};
use crate::builder::Builder;
use crate::evaluate::identity;
use crate::ir::{
    Alu, Combine, Kind, Ordered, Own, Results, Scope, Shader, Stage, SubgroupOperation,
    SystemValue, Value, Width,
};
use crate::machine::Register;
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// The first shared word that is free: those before say which workgroup runs.
const FREE_SHARED: u16 = 4;
/// The shared word that says which lanes take part.
const TAKING_PART: Register = Register::fixed(SHARED, FREE_SHARED + 4, 1);
const LANES_IN_WORD: u8 = 32;

const fn shared_word(at: u8) -> Register {
    Register::fixed(SHARED, FREE_SHARED + at as u16, 1)
}

/// Whether sums over the lanes before are made here, not written out in the shared form.
pub(super) const fn has_scan(_combine: Combine, width: Width) -> bool {
    matches!(width, Width::W32)
}

struct Names;

impl Rewriter for Names {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::Subgroup {
            operation,
            value: Some(value),
            index,
            cluster,
        } = kind
        else {
            return Some(kind);
        };
        Some(match (operation, index) {
            (SubgroupOperation::Read, Some(index)) => {
                let lane = builder.system(SystemValue::SubgroupInvocation);
                Kind::Own(Box::new(Own {
                    number: own::OF_LANE,
                    detail: 0,
                    arguments: alloc::vec![value, index, lane],
                    is_effect: false,
                    differs: true,
                    is_shared: false,
                }))
            }
            (SubgroupOperation::Reduce(_), _) if cluster > 0 => {
                let lane = builder.system(SystemValue::SubgroupInvocation);
                let by = builder.integer(cluster.ilog2());
                Kind::Subgroup {
                    operation,
                    value: Some(value),
                    index: Some(builder.alu(Alu::ShiftRight, &[lane, by])),
                    cluster,
                }
            }
            _ => Kind::Subgroup {
                operation,
                value: Some(value),
                index,
                cluster,
            },
        })
    }
}

/// Gives the operations that name lanes the number of the lane itself.
pub(super) fn name_lanes(shader: &mut Shader) {
    rewrite(shader, &mut Names);
}

const LANES_WITHOUT: Opcode = Opcode::JumpWhere {
    voters: Voters::Each,
    is_inverted: true,
};

impl Selector<'_> {
    /// Leaves `word` of the first lane that runs in a shared register.
    fn share(&mut self, to: Register, word: Operand) {
        self.push(AdrenoInstruction::new(Opcode::Move, Some(to), &[word]));
    }

    pub(super) fn shared(&mut self, from: Register) -> Operand {
        self.compute(Opcode::Move, &[Operand::of(from)])
    }

    /// Notes that `result` is in the first shared words.
    fn keep_shared(&mut self, result: Value) {
        let words: Vec<Operand> = (0..words_of(self.width(result)))
            .map(|at| self.shared(shared_word(at)))
            .collect();
        self.keep_all(result, &words);
    }

    /// Sets what a branch reads to whether two words are the same.
    fn ask_same(&mut self, a: Operand, b: Operand) {
        let opcode = Opcode::Compare(Compared::Unsigned, Condition::Equal);
        self.emit(AdrenoInstruction::new(opcode, Some(CONDITION), &[a, b]));
    }

    /// `value` of the lane number `index`, for lanes that each know their own number.
    pub(super) fn of_lane(&mut self, result: Value, value: Value, index: Value, lane: Value) {
        let words = self.words(value);
        let wanted = self.read(index);
        let lane = self.read(lane);
        if !self.divergence.differs(index) {
            self.share_where_same(&words, lane, wanted);
            self.keep_shared(result);
            return;
        }
        let counter = self.register(1);
        self.fill(counter, &[Operand::ZERO]);
        let found = self.register(words.len() as u8);
        self.fill(found, &alloc::vec![Operand::ZERO; words.len()]);
        let head = self.start_round();
        let number = Operand::of(counter);
        self.share_where_same(&words, lane, number);
        let is_wanted = self.compare(Compared::Unsigned, Condition::Equal, wanted, number);
        let taken: Vec<Operand> = (0..found.size)
            .map(|at| {
                let shared = self.shared(shared_word(at));
                self.select(is_wanted, shared, Operand::of(found.part(at, 1)))
            })
            .collect();
        self.fill(found, &taken);
        let next = self.two(Two::Add, number, Operand::word(1));
        self.fill(counter, &[next]);
        let end = self.mark_ahead();
        let lanes = Operand::word(self.prepared.lanes.into());
        self.ask_same(Operand::of(counter), lanes);
        self.part(
            Opcode::JumpWhere {
                voters: Voters::Each,
                is_inverted: false,
            },
            end,
        );
        self.finish_round(head);
        self.begin(end);
        self.keep_all(result, &Self::all_words(found));
    }

    /// Has the lanes for which two words are the same leave `words` in the shared ones.
    fn share_where_same(&mut self, words: &[Operand], a: Operand, b: Operand) {
        let after = self.mark_ahead();
        self.ask_same(a, b);
        self.part(LANES_WITHOUT, after);
        for (at, &word) in (0..).zip(words) {
            self.share(shared_word(at), word);
        }
        self.arrive(after);
    }

    /// 1 where any, or all, lanes have something in `word`.
    fn vote(&mut self, voters: Voters, word: Operand) -> Operand {
        let answer = self.register(1);
        let is_all = voters == Voters::All;
        let [given, changed] = [true, false].map(|is_first| Operand::word(is_first.into()));
        self.fill(answer, &[given]);
        self.ask_word(word);
        let after = self.mark_ahead();
        let opcode = Opcode::JumpWhere {
            voters: if is_all { Voters::All } else { Voters::Any },
            is_inverted: false,
        };
        self.part(opcode, after);
        self.fill(answer, &[changed]);
        self.arrive(after);
        Operand::of(answer)
    }

    /// The lanes for which `value` holds, a bit each.
    fn ballot(&mut self, results: Results, value: Value) {
        let count = self.prepared.lanes / LANES_IN_WORD;
        for at in 0..count {
            self.share(shared_word(at), Operand::ZERO);
        }
        let word = self.read(value);
        self.ask_word(word);
        let after = self.mark_ahead();
        self.part(LANES_WITHOUT, after);
        let bits = Register::fixed(SHARED, FREE_SHARED, count);
        self.push(AdrenoInstruction::new(
            Opcode::RunningLanes,
            Some(bits),
            &[],
        ));
        self.arrive(after);
        for (at, value) in (0..).zip(results.iter()) {
            let word = match at < count {
                true => self.shared(shared_word(at)),
                false => Operand::ZERO,
            };
            self.keep_one(value, word);
        }
    }

    /// Has one lane after another combine its word with the shared one, and gives each what was
    /// there before it, or after it.
    fn combine_in_turn(&mut self, combine: Combine, word: Operand, is_before: bool) -> Operand {
        let nothing = Operand::word(identity(combine, Width::W32) as u32);
        let total = shared_word(0);
        self.share(total, nothing);
        let own = self.register(1);
        let head = self.start_round();
        let [others, end] = [(); 2].map(|()| self.mark_ahead());
        self.part(Opcode::LeaveOne, others);
        let before = self.shared(total);
        let after = self.combined(combine, before, word);
        self.share(total, after);
        self.fill(own, &[if is_before { before } else { after }]);
        self.jump(end);
        self.begin(others);
        self.finish_round(head);
        self.begin(end);
        Operand::of(own)
    }

    /// The same among the lanes with the same number in `cluster`, one such group after another.
    fn combine_by_cluster(&mut self, combine: Combine, word: Operand, cluster: Operand) -> Operand {
        let whole = self.register(1);
        let head = self.start_round();
        let [others, end] = [(); 2].map(|()| self.mark_ahead());
        self.share(TAKING_PART, cluster);
        let first = self.shared(TAKING_PART);
        self.ask_same(first, cluster);
        self.part(LANES_WITHOUT, others);
        self.combine_in_turn(combine, word, false);
        let total = self.shared(shared_word(0));
        self.fill(whole, &[total]);
        self.jump(end);
        self.begin(others);
        self.finish_round(head);
        self.begin(end);
        Operand::of(whole)
    }

    fn exchange(&mut self, result: Value, value: Value, partner: Partner, lane: Option<Operand>) {
        let own = self.read_vector(value);
        let words: Vec<Operand> = (0..own.size)
            .map(|at| {
                let mut operands = alloc::vec![Operand::of(own.part(at, 1))];
                operands.extend(lane);
                self.compute(Opcode::Shuffle(partner), &operands)
            })
            .collect();
        self.keep_all(result, &words);
    }

    /// Whether `value` is the same in all lanes that run.
    fn is_same_in_all(&mut self, value: Value) -> Operand {
        let width = self.width(value);
        let mut differing = Operand::ZERO;
        for (at, word) in (0..).zip(self.words(value)) {
            let word = match width {
                Width::W8 | Width::W16 => self.filled(word, width, false),
                _ => word,
            };
            self.share(shared_word(at), word);
            let first = self.shared(shared_word(at));
            let own = self.two(Two::Xor, word, first);
            differing = match at {
                0 => own,
                _ => self.two(Two::Or, differing, own),
            };
        }
        let is_same = self.compare(
            Compared::Unsigned,
            Condition::Equal,
            differing,
            Operand::ZERO,
        );
        self.vote(Voters::All, is_same)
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
            let is_first = self.register(1);
            self.fill(is_first, &[Operand::ZERO]);
            let after = self.mark_ahead();
            self.part(Opcode::LeaveOne, after);
            self.fill(is_first, &[Operand::word(1)]);
            self.arrive(after);
            self.hold(result, Held::Vector(is_first));
            return;
        };
        match operation {
            SubgroupOperation::Elect => {}
            SubgroupOperation::All | SubgroupOperation::Any => {
                let word = self.read(value);
                let voters = match operation {
                    SubgroupOperation::All => Voters::All,
                    _ => Voters::Any,
                };
                let answer = self.vote(voters, word);
                self.keep_one(result, answer);
            }
            SubgroupOperation::AllEqual => {
                let answer = self.is_same_in_all(value);
                self.keep_one(result, answer);
            }
            SubgroupOperation::BroadcastFirst => {
                for (at, word) in (0..).zip(self.words(value)) {
                    self.share(shared_word(at), word);
                }
                self.keep_shared(result);
            }
            SubgroupOperation::Read => self.unsupported("a lane without a number"),
            SubgroupOperation::QuadRead => {
                let lane = index.map_or(Operand::ZERO, |index| self.read(index));
                self.exchange(result, value, Partner::Named, Some(lane));
            }
            SubgroupOperation::Ballot => self.ballot(results, value),
            SubgroupOperation::QuadSwapHorizontal => {
                self.exchange(result, value, Partner::Across, None);
            }
            SubgroupOperation::QuadSwapVertical => {
                self.exchange(result, value, Partner::Down, None);
            }
            SubgroupOperation::QuadSwapDiagonal => {
                self.exchange(result, value, Partner::Diagonal, None);
            }
            SubgroupOperation::Reduce(combine) => {
                let word = self.read(value);
                let total = match index.filter(|_| cluster > 0) {
                    Some(index) => {
                        let number = self.read(index);
                        self.combine_by_cluster(combine, word, number)
                    }
                    None => {
                        self.combine_in_turn(combine, word, false);
                        self.shared(shared_word(0))
                    }
                };
                self.keep_one(result, total);
            }
            SubgroupOperation::InclusiveScan(combine)
            | SubgroupOperation::ExclusiveScan(combine) => {
                let word = self.read(value);
                let is_before = matches!(operation, SubgroupOperation::ExclusiveScan(_));
                let total = self.combine_in_turn(combine, word, is_before);
                self.keep_one(result, total);
            }
        }
    }

    /// Gives up the fragments for which `condition` holds; they go on without effect.
    pub(super) fn demote(&mut self, condition: Option<Value>) {
        match condition {
            None => self.ask_word(Operand::word(1)),
            Some(value) => {
                if self.ask(value) {
                    let word = self.read(value);
                    self.ask_word(word);
                }
            }
        }
        self.push(AdrenoInstruction::new(Opcode::GiveUp, None, &[]));
    }

    pub(super) fn barrier(&mut self, execution: Option<Scope>, memory: Scope, ordered: Ordered) {
        let is_compute = self.shader.stage == Stage::Compute;
        let size: u32 = self.shader.execution.workgroup.iter().product();
        let has_more_waves = is_compute && size > u32::from(self.prepared.lanes);
        let reaches_out = memory > Scope::Subgroup;
        let is_global = ordered.buffers || ordered.images || ordered.outputs;
        let is_shared = ordered.shared && has_more_waves;
        if reaches_out && (is_global || is_shared) {
            let global = if is_global { fence::GLOBAL } else { 0 };
            let kinds = fence::READS | fence::WRITES | fence::SHARED | global;
            self.push(AdrenoInstruction::new(Opcode::Fence(kinds), None, &[]));
        }
        let is_wide = matches!(memory, Scope::QueueFamily | Scope::Device);
        if is_wide && is_global && self.generation >= Generation::Adreno7 {
            self.push(AdrenoInstruction::new(Opcode::DropCached, None, &[]));
        }
        if has_more_waves && execution.is_some_and(|scope| scope > Scope::Subgroup) {
            self.push(AdrenoInstruction::new(Opcode::MeetWorkgroup, None, &[]));
        }
    }
}
