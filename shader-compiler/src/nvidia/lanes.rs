//! What lanes do together: votes, exchanges, sums over all of them, and barriers.

use super::glue::table;
use super::instruction::{
    Condition, NvidiaInstruction, Opcode, Operand, Partner, Reach, Reduction, Rounding, SCALAR,
    Truth, VECTOR, Vote,
};
use super::prepare::system;
use super::select::Selector;
use super::{CompileError, LANES};
use crate::evaluate::identity;
use crate::ir::{Combine, Ordered, Results, Scope, Stage, SubgroupOperation, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

/// The bits by which a pixel's number differs from the one beside, below and across from it.
pub(super) const NEXT_ACROSS: u32 = 1;
pub(super) const NEXT_DOWN: u32 = 2;
const DIAGONAL: u32 = 3;

/// Which lanes an exchange stays among: the highest number within a group, and above it the
/// bits that say which group.
const AMONG_ALL: Operand = Operand::word(0x1F);
const WITHIN_QUAD: Operand = Operand::word(0x1C03);

/// Whether sums over the lanes before are made here, not written out in the shared form.
pub(super) const fn has_scan(_combine: Combine, width: Width) -> bool {
    matches!(width, Width::W32)
}

const fn reduction_of(combine: Combine) -> Option<(Reduction, bool)> {
    Some(match combine {
        Combine::IAdd => (Reduction::Sum, false),
        Combine::UMin => (Reduction::Least, false),
        Combine::SMin => (Reduction::Least, true),
        Combine::UMax => (Reduction::Most, false),
        Combine::SMax => (Reduction::Most, true),
        Combine::And => (Reduction::And, false),
        Combine::Or => (Reduction::Or, false),
        Combine::Xor => (Reduction::Xor, false),
        _ => return None,
    })
}

/// Whether the hardware combines the numbers of all lanes in one step.
pub(super) const fn is_reduced_at_once(combine: Combine) -> bool {
    reduction_of(combine).is_some()
}

/// A sum over the lanes before that is being made.
struct Scan {
    combine: Combine,
    /// What each lane has so far.
    total: Operand,
    /// The nearest lane before those the total has, all ones where there is none.
    before: Operand,
}

impl Selector<'_> {
    /// One of the hardware's registers.
    pub(super) fn system(&mut self, number: u8) -> Operand {
        let result = self.vector_register(1);
        self.push(NvidiaInstruction::new(
            Opcode::ReadSystem(number),
            Some(result),
            &[],
        ));
        Operand::of(result)
    }

    fn bits_of(&mut self, table: u8, file: u8, a: Operand, b: Operand) -> Operand {
        self.word(Opcode::Logic(table), file, &[a, b, Operand::ZERO])
    }

    /// The lanes that run and in which `truth` holds, a bit each.
    fn ballot(&mut self, truth: Truth) -> Operand {
        let file = if self.can_share() { SCALAR } else { VECTOR };
        let result = self.register(file, 1);
        let own = NvidiaInstruction::new(Opcode::Vote(Vote::Any), Some(result), &[]);
        self.push(own.with(&[truth]));
        Operand::of(result)
    }

    fn vote(&mut self, vote: Vote, truth: Truth) -> Register {
        let answer = self.truth_register();
        let own = NvidiaInstruction::asking(Opcode::Vote(vote), answer, &[]);
        self.push(own.with(&[truth]));
        answer
    }

    /// The number of the highest lane in `lanes`, all ones where there is none.
    fn highest(&mut self, lanes: Operand) -> Operand {
        let opcode = Opcode::FindHighest {
            is_signed: false,
            gives_distance: false,
        };
        let file = lanes.register().map_or(VECTOR, |register| register.file);
        self.word(opcode, file, &[lanes])
    }

    /// The number of the lowest lane in `lanes`.
    fn lowest(&mut self, lanes: Operand) -> Operand {
        let opcode = Opcode::FindHighest {
            is_signed: false,
            gives_distance: true,
        };
        let file = lanes.register().map_or(VECTOR, |register| register.file);
        let turned = self.word(Opcode::ReverseBits, file, &[lanes]);
        self.word(opcode, file, &[turned])
    }

    /// The word each lane's partner has.
    fn shuffled(
        &mut self,
        word: Register,
        partner: Partner,
        lane: Operand,
        among: Operand,
    ) -> Register {
        let lane = match lane.known() {
            Some(lane) => Operand::word(lane & 0x1F),
            None => Operand::of(self.in_vector(&[lane])),
        };
        let result = self.vector_register(1);
        let operands = [Operand::of(word), lane, among];
        let opcode = Opcode::Shuffle(partner);
        self.push(NvidiaInstruction::new(opcode, Some(result), &operands));
        result
    }

    /// The word of another pixel of the quad.
    pub(super) fn of_quad(&mut self, word: Register, partner: Partner, lane: Operand) -> Register {
        self.shuffled(word, partner, lane, WITHIN_QUAD)
    }

    /// Gives `result` the words of `value` of each lane's partner.
    fn exchange(
        &mut self,
        result: Value,
        value: Value,
        (partner, lane): (Partner, Operand),
        among: Operand,
    ) {
        let own = self.read_vector(value);
        let words: Vec<Operand> = (0..own.size)
            .map(|word| Operand::of(self.shuffled(own.part(word, 1), partner, lane, among)))
            .collect();
        self.keep_moved(result, &words);
    }

    /// Notes that `result` is these words, or whether the only one isn't zero.
    fn keep_moved(&mut self, result: Value, words: &[Operand]) {
        if self.width(result) == Width::Bool {
            let operands = [words[0], Operand::ZERO];
            let truth = self.compare(Condition::NotEqual, VECTOR, operands, false);
            self.keep_truth(result, truth);
            return;
        }
        let register = self.in_vector(words);
        self.keep(result, register);
    }

    /// `value` with nothing of its own above its bits.
    fn exact_words(&mut self, value: Value) -> Register {
        let width = self.width(value);
        if !matches!(width, Width::W8 | Width::W16) {
            return self.read_vector(value);
        }
        let word = self.read(value);
        let word = self.filled(word, width, false, VECTOR);
        self.in_vector(&[word])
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
            let running = self.ballot(Truth::ALWAYS);
            let before = self.system(system::LANES_BEFORE);
            let earlier = self.bits_of(table::AND, VECTOR, before, running);
            let operands = [earlier, Operand::ZERO];
            let is_first = self.compare(Condition::Equal, VECTOR, operands, false);
            self.keep_truth(result, is_first);
            return;
        };
        match operation {
            SubgroupOperation::Elect => {}
            SubgroupOperation::All | SubgroupOperation::Any => {
                let truth = self.mask(value);
                let vote = match operation {
                    SubgroupOperation::All => Vote::All,
                    _ => Vote::Any,
                };
                let answer = self.vote(vote, truth);
                self.keep_truth(result, answer);
            }
            SubgroupOperation::AllEqual => {
                let words = self.exact_words(value);
                let answer = self.truth_register();
                let opcode = Opcode::MatchAll {
                    is_wide: words.size == 2,
                };
                let operands = [Operand::of(words)];
                self.push(NvidiaInstruction::asking(opcode, answer, &operands));
                self.keep_truth(result, answer);
            }
            SubgroupOperation::BroadcastFirst => {
                let running = self.ballot(Truth::ALWAYS);
                let lane = self.lowest(running);
                self.exchange(result, value, (Partner::Named, lane), AMONG_ALL);
            }
            SubgroupOperation::Read | SubgroupOperation::QuadRead => {
                let Some(index) = index else {
                    self.unsupported("a lane without a number");
                    return;
                };
                let lane = self.read(index);
                let among = match operation {
                    SubgroupOperation::Read => AMONG_ALL,
                    _ => WITHIN_QUAD,
                };
                self.exchange(result, value, (Partner::Named, lane), among);
            }
            SubgroupOperation::Ballot => {
                let truth = self.mask(value);
                let bits = self.ballot(truth);
                for (word, value) in (0..).zip(results.iter()) {
                    let word = if word == 0 { bits } else { Operand::ZERO };
                    self.keep_one(value, word);
                }
            }
            SubgroupOperation::QuadSwapHorizontal
            | SubgroupOperation::QuadSwapVertical
            | SubgroupOperation::QuadSwapDiagonal => {
                let differing = match operation {
                    SubgroupOperation::QuadSwapHorizontal => NEXT_ACROSS,
                    SubgroupOperation::QuadSwapVertical => NEXT_DOWN,
                    _ => DIAGONAL,
                };
                let partner = (Partner::Across, Operand::word(differing));
                self.exchange(result, value, partner, WITHIN_QUAD);
            }
            SubgroupOperation::Reduce(combine) => self.reduce(result, combine, value, cluster),
            SubgroupOperation::InclusiveScan(combine) => {
                let own = self.read_vector(value);
                let running = self.ballot(Truth::ALWAYS);
                let mut scan = self.start_scan(combine, Operand::of(own), running);
                self.combine_up(&mut scan, LANES.into());
                self.keep_one(result, scan.total);
            }
            SubgroupOperation::ExclusiveScan(combine) => {
                let own = self.read_vector(value);
                let running = self.ballot(Truth::ALWAYS);
                let mut scan = self.start_scan(combine, Operand::of(own), running);
                scan.total = self.of_lane_before(&scan);
                self.combine_up(&mut scan, LANES.into());
                self.keep_one(result, scan.total);
            }
        }
    }

    /// `a` and `b` combined, a word of each lane.
    fn combined(&mut self, combine: Combine, a: Operand, b: Operand) -> Operand {
        const W32: Width = Width::W32;
        const NEAREST: Rounding = Rounding::Nearest;
        let operands = [a, b];
        let logic = |table: u8| (Opcode::Logic(table), [a, b, Operand::ZERO]);
        let (opcode, three) = match combine {
            Combine::IAdd => (Opcode::Add3 { has_carry: false }, [a, b, Operand::ZERO]),
            Combine::IMul => (Opcode::MultiplyAdd, [a, b, Operand::ZERO]),
            Combine::And => logic(table::AND),
            Combine::Or => logic(table::OR),
            Combine::Xor => logic(table::XOR),
            Combine::FAdd => {
                return Operand::of(self.float_result(Opcode::FAdd, W32, &operands, NEAREST));
            }
            Combine::FMul => {
                return Operand::of(self.float_result(Opcode::FMul, W32, &operands, NEAREST));
            }
            Combine::FMin | Combine::FMax => {
                let is_least = combine == Combine::FMin;
                return Operand::of(self.extreme_float(is_least, W32, &operands));
            }
            Combine::UMin | Combine::SMin | Combine::UMax | Combine::SMax => {
                let is_least = matches!(combine, Combine::UMin | Combine::SMin);
                let is_signed = matches!(combine, Combine::SMin | Combine::SMax);
                return Operand::of(self.extreme_whole(is_least, is_signed, operands));
            }
        };
        self.word(opcode, VECTOR, &three)
    }

    fn start_scan(&mut self, combine: Combine, total: Operand, among: Operand) -> Scan {
        let earlier = self.system(system::LANES_BEFORE);
        let earlier = self.bits_of(table::AND, VECTOR, earlier, among);
        Scan {
            combine,
            total,
            before: self.highest(earlier),
        }
    }

    /// Whether each lane has one before those its total has.
    fn has_before(&mut self, scan: &Scan) -> Truth {
        let operands = [scan.before, Operand::ZERO];
        Truth::of(self.compare(Condition::GreaterEqual, VECTOR, operands, true))
    }

    fn of_named(&mut self, word: Operand, lane: Operand) -> Operand {
        let word = self.in_vector(&[word]);
        Operand::of(self.shuffled(word, Partner::Named, lane, AMONG_ALL))
    }

    /// The total of the lane before, or what changes nothing where there is none.
    fn of_lane_before(&mut self, scan: &Scan) -> Operand {
        let has_before = self.has_before(scan);
        let other = self.of_named(scan.total, scan.before);
        let nothing = Operand::word(identity(scan.combine, Width::W32) as u32);
        Operand::of(self.select(has_before, VECTOR, other, nothing))
    }

    /// Adds what the lanes before have to each lane's total: every step takes in as many more
    /// lanes as the totals had, so `lanes` of them need only as many steps as their number has
    /// bits.
    fn combine_up(&mut self, scan: &mut Scan, lanes: u32) {
        for _ in 0..lanes.min(LANES.into()).ilog2() {
            let has_before = self.has_before(scan);
            let other = self.of_named(scan.total, scan.before);
            let further = self.of_named(scan.before, scan.before);
            let total = self.combined(scan.combine, other, scan.total);
            scan.total = Operand::of(self.select(has_before, VECTOR, total, scan.total));
            let nobody = Operand::word(u32::MAX);
            scan.before = Operand::of(self.select(has_before, VECTOR, further, nobody));
        }
    }

    /// The running lanes of each lane's group of `size`.
    fn cluster(&mut self, running: Operand, size: u32) -> Operand {
        if size == 0 || size >= LANES.into() {
            return running;
        }
        let lane = self.system(system::LANE);
        let first = self.bits_of(table::AND, VECTOR, lane, Operand::word(!(size - 1)));
        let group = Operand::word((1 << size) - 1);
        let group = self.shift_word(VECTOR, group, first, false, false);
        self.bits_of(table::AND, VECTOR, Operand::of(group), running)
    }

    fn reduce(&mut self, result: Value, combine: Combine, value: Value, cluster: u32) {
        let own = Operand::of(self.read_vector(value));
        if self.is_scalar[result.index()]
            && let Some((reduction, is_signed)) = reduction_of(combine)
        {
            let opcode = Opcode::ReduceShared {
                reduction,
                is_signed,
            };
            let register = self.register(SCALAR, 1);
            self.push(NvidiaInstruction::new(opcode, Some(register), &[own]));
            self.keep(result, register);
            return;
        }
        let running = self.ballot(Truth::ALWAYS);
        let among = self.cluster(running, cluster);
        let mut scan = self.start_scan(combine, own, among);
        let size = if cluster == 0 { LANES.into() } else { cluster };
        self.combine_up(&mut scan, size);
        let last = self.highest(among);
        let total = self.of_named(scan.total, last);
        self.keep_one(result, total);
    }

    pub(super) fn barrier(&mut self, execution: Option<Scope>, memory: Scope, ordered: Ordered) {
        let [across, down, deep] = self.shader.execution.workgroup;
        let is_compute = self.shader.stage == Stage::Compute;
        let has_others = is_compute && across * down * deep > u32::from(LANES);
        let is_of_all = ordered.buffers || ordered.images;
        let fence = |reach: Reach| NvidiaInstruction::new(Opcode::Fence(reach), None, &[]);
        match memory {
            Scope::Invocation => {}
            Scope::QueueFamily | Scope::Device if is_of_all => {
                self.push(NvidiaInstruction::new(Opcode::WriteBack, None, &[]));
                self.push(fence(Reach::Far));
                self.push(NvidiaInstruction::new(Opcode::DropCached, None, &[]));
            }
            _ if is_of_all || ordered.shared && has_others => self.push(fence(Reach::Near)),
            _ => {}
        }
        let is_together = matches!(
            execution,
            Some(Scope::Workgroup | Scope::QueueFamily | Scope::Device)
        );
        if is_together && has_others {
            self.push(NvidiaInstruction::new(Opcode::MeetWorkgroup, None, &[]));
        }
    }

    /// Goes on only for the sake of the quad, where the condition holds.
    pub(super) fn demote(&mut self, condition: Option<Value>) {
        if self.shader.stage != Stage::Fragment {
            self.error
                .get_or_insert(CompileError::Unsupported("giving up what isn't a fragment"));
            return;
        }
        let guard = match condition {
            Some(condition) => self.mask(condition),
            None => Truth::ALWAYS,
        };
        if guard != Truth::NEVER {
            self.push(NvidiaInstruction {
                guard,
                ..NvidiaInstruction::new(Opcode::GiveUp, None, &[])
            });
        }
    }

    pub(super) fn clock(&mut self, results: Results) {
        let result = self.vector_register(2);
        self.push(NvidiaInstruction::new(Opcode::ReadClock, Some(result), &[]));
        self.keep_words(results, &Self::all_words(result));
    }
}
