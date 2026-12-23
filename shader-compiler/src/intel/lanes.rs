//! What lanes do together: ask, share, combine and wait for each other.

use super::Generation;
use super::arguments::Argument;
use super::glue::{flag_bits, gather};
use super::instruction::{IntelInstruction, Message, Operand, SCALAR, Stride, Type, VECTOR, named};
use super::memory::{word_at, zeroes};
use super::opcodes::{Condition, Opcode, Unit, function};
use super::select::Selector;
use super::stages::BARRIER_WORD;
use crate::evaluate::identity;
use crate::ir::{Combine, Ordered, Results, Scope, Stage, SubgroupOperation, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

/// Whether scans of values of `width` are done here.
pub(super) const fn has_scan(combine: Combine, width: Width) -> bool {
    match width {
        Width::W32 => true,
        Width::W16 => is_of_floats(combine),
        _ => false,
    }
}

const fn is_of_floats(combine: Combine) -> bool {
    matches!(
        combine,
        Combine::FAdd | Combine::FMul | Combine::FMin | Combine::FMax
    )
}

/// How two numbers are combined: the instruction, what it compares, and how it reads them.
const fn combining(combine: Combine) -> (Opcode, Option<Condition>, Type) {
    const LEAST: Option<Condition> = Some(Condition::Less);
    const MOST: Option<Condition> = Some(Condition::GreaterEqual);
    match combine {
        Combine::IAdd => (Opcode::Add, None, Type::U32),
        Combine::FAdd => (Opcode::Add, None, Type::F32),
        Combine::IMul => (Opcode::Mul, None, Type::U32),
        Combine::FMul => (Opcode::Mul, None, Type::F32),
        Combine::UMin => (Opcode::Sel, LEAST, Type::U32),
        Combine::SMin => (Opcode::Sel, LEAST, Type::S32),
        Combine::FMin => (Opcode::Sel, LEAST, Type::F32),
        Combine::UMax => (Opcode::Sel, MOST, Type::U32),
        Combine::SMax => (Opcode::Sel, MOST, Type::S32),
        Combine::FMax => (Opcode::Sel, MOST, Type::F32),
        Combine::And => (Opcode::And, None, Type::U32),
        Combine::Or => (Opcode::Or, None, Type::U32),
        Combine::Xor => (Opcode::Xor, None, Type::U32),
    }
}

/// Some lanes of a row: the first, how far apart they are and how many.
#[derive(Clone, Copy)]
struct Every {
    first: u8,
    step: u8,
    count: u8,
}

impl Every {
    fn of(self, row: Register, kind: Type) -> Operand {
        Operand::at(
            row,
            u16::from(self.first) * 4,
            kind,
            Stride::every(self.step),
        )
    }
}

/// A scan under way: what each lane has so far, with nothing for those that don't run.
struct Scan {
    combine: Combine,
    total: Register,
    is_half: bool,
}

impl Selector<'_> {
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
            let running = self.running();
            let first = self.first_of(running);
            let operands = [Operand::word(1), Operand::of(first, Type::U32)];
            let bit = self.shared(Opcode::Shl, &operands);
            let mask = self.combine(Opcode::Mov, &[Operand::of(bit, Type::U16)]);
            self.keep_truth(result, mask);
            return;
        };
        match operation {
            SubgroupOperation::Elect => {}
            SubgroupOperation::All => {
                let mask = self.mask(value);
                let running = self.running();
                let operands = [flag_bits(running), flag_bits(mask).negated()];
                let against = self.combine(Opcode::And, &operands);
                self.keep_none(result, against);
            }
            SubgroupOperation::Any => {
                let mask = self.mask(value);
                let running = self.running();
                let operands = [flag_bits(running), flag_bits(mask)];
                let there = self.combine(Opcode::And, &operands);
                let any = self.any_of(there);
                self.keep(result, any);
            }
            SubgroupOperation::AllEqual => {
                let vector = self.read_vector(value);
                let first = self.first_lane(vector);
                let mut differing: Option<Register> = None;
                for word in 0..self.word_count(vector) {
                    let operands =
                        [vector, first].map(|of| Operand::of(self.word_of(of, word), Type::U32));
                    let differs = self.compare(Condition::NotEqual, &operands);
                    differing = Some(match differing {
                        None => differs,
                        Some(before) => self.combine(Opcode::Or, &[before, differs].map(flag_bits)),
                    });
                }
                let running = self.running();
                if let Some(differing) = differing {
                    let differing = self.combine(Opcode::And, &[differing, running].map(flag_bits));
                    self.keep_none(result, differing);
                }
            }
            SubgroupOperation::BroadcastFirst => {
                let register = self.read_shared(value);
                self.keep(result, register);
            }
            SubgroupOperation::Read => match index {
                Some(index) if self.divergence.differs(index) => {
                    let vector = self.read_vector(value);
                    let lane = Operand::of(self.read_vector(index), Type::U32);
                    let words: Vec<Operand> = (0..self.word_count(vector))
                        .map(|word| {
                            let from = Operand::of(self.word_of(vector, word), Type::U32);
                            Operand::of(self.shuffled(from, lane), Type::U32)
                        })
                        .collect();
                    self.keep_joined(result, &words);
                }
                Some(index) => {
                    let vector = self.read_vector(value);
                    let lane = self.read_shared(index);
                    let register = self.pick_lane(vector, lane);
                    self.keep(result, register);
                }
                None => self.unsupported("a lane without a number"),
            },
            SubgroupOperation::Ballot => {
                let mask = self.mask(value);
                let running = self.running();
                let ballot = self.combine(Opcode::And, &[running, mask].map(flag_bits));
                let bits = self.shared(Opcode::Mov, &[flag_bits(ballot)]);
                for (word, value) in (0..).zip(results.iter()) {
                    let register = match word {
                        0 => bits,
                        _ => self.join(SCALAR, &[Operand::ZERO]),
                    };
                    self.keep(value, register);
                }
            }
            SubgroupOperation::Reduce(combine) => self.reduce(result, combine, value, cluster),
            SubgroupOperation::InclusiveScan(combine) => {
                let scan = self.start_scan(combine, value);
                self.combine_up(&scan, self.lanes());
                let row = Self::row_operand(scan.total, Type::U32);
                self.end_scan(result, &scan, row);
            }
            SubgroupOperation::ExclusiveScan(combine) => {
                let mut scan = self.start_scan(combine, value);
                scan.total = self.moved_up(&scan);
                self.combine_up(&scan, self.lanes());
                let row = Self::row_operand(scan.total, Type::U32);
                self.end_scan(result, &scan, row);
            }
            SubgroupOperation::QuadSwapHorizontal => self.in_quad(result, value, [1, 0, 3, 2]),
            SubgroupOperation::QuadSwapVertical => self.in_quad(result, value, [2, 3, 0, 1]),
            SubgroupOperation::QuadSwapDiagonal => self.in_quad(result, value, [3, 2, 1, 0]),
            SubgroupOperation::QuadRead => {
                let lane = index.and_then(|index| self.known[index.index()]);
                match lane {
                    Some(lane) => self.in_quad(result, value, [lane as u8 & 3; 4]),
                    None => self.unsupported("a pixel of the quad chosen while running"),
                }
            }
        }
    }

    /// Whether `flag` has any lane, as a word all share.
    fn any_of(&mut self, flag: Register) -> Register {
        let bits = self.shared(Opcode::Mov, &[flag_bits(flag)]);
        let operands = [Operand::of(bits, Type::U32), Operand::word(1)];
        self.extreme(Condition::Less, Type::U32, SCALAR, &operands)
    }

    /// Notes that `result` holds when `flag` has no lane.
    fn keep_none(&mut self, result: Value, flag: Register) {
        let any = self.any_of(flag);
        let none = self.shared(
            Opcode::Xor,
            &[Operand::of(any, Type::U32), Operand::word(1)],
        );
        self.keep(result, none);
    }

    fn keep_joined(&mut self, result: Value, words: &[Operand]) {
        let register = match *words {
            [Operand::Region(only)] => only.register,
            _ => self.join(VECTOR, words),
        };
        self.keep(result, register);
    }

    /// What the lane each lane names in `lane` has.
    fn shuffled(&mut self, from: Operand, lane: Operand) -> Register {
        let result = self.vector_register(1);
        self.push(IntelInstruction {
            is_early: true,
            ..IntelInstruction::new(
                Opcode::PShuffle,
                self.lanes(),
                Operand::of(result, Type::U32),
                &[from, lane],
            )
        });
        result
    }

    /// What the lanes named have, for each lane of a quad.
    fn in_quad(&mut self, result: Value, value: Value, lanes: [u8; 4]) {
        let vector = self.read_vector(value);
        let words: Vec<Operand> = (0..self.word_count(vector))
            .map(|word| {
                let row = self.of_quads(self.word_of(vector, word), lanes);
                Operand::of(self.from_row(row), Type::U32)
            })
            .collect();
        self.keep_joined(result, &words);
    }

    /// Fills a new row with one word, for whichever lanes run.
    fn filled_row(&mut self, word: u32) -> Register {
        let row = self.row_register();
        self.push(IntelInstruction::whole(
            Opcode::Mov,
            self.lanes(),
            Self::row_operand(row, Type::U32),
            &[Operand::word(word)],
        ));
        row
    }

    /// Writes some lanes of a row, whichever run.
    fn write_every(&mut self, row: Register, to: Every, from: Operand) {
        self.push(IntelInstruction {
            is_updated: true,
            ..IntelInstruction::whole(Opcode::Mov, to.count, to.of(row, Type::U32), &[from])
        });
    }

    fn start_scan(&mut self, combine: Combine, value: Value) -> Scan {
        let is_half = self.width(value) == Width::W16;
        let given = match is_half {
            true => {
                let half = self.read(value, Type::F16);
                let whole = self.compute(Opcode::Mov, Type::F32, VECTOR, &[half]);
                Operand::of(whole, Type::U32)
            }
            false => self.read(value, Type::U32),
        };
        let total = self.filled_row(identity(combine, Width::W32) as u32);
        self.push(IntelInstruction {
            is_updated: true,
            ..IntelInstruction::new(
                Opcode::Mov,
                self.lanes(),
                Self::row_operand(total, Type::U32),
                &[given],
            )
        });
        Scan {
            combine,
            total,
            is_half,
        }
    }

    /// Hands each lane its word of `from`.
    fn end_scan(&mut self, result: Value, scan: &Scan, from: Operand) {
        let register = match scan.is_half {
            true => {
                let whole = self.compute(Opcode::Mov, Type::U32, VECTOR, &[from]);
                let whole = Operand::of(whole, Type::F32);
                self.compute(Opcode::Mov, Type::F16, VECTOR, &[whole])
            }
            false => self.by_lane(Opcode::Mov, &[from]),
        };
        self.keep(result, register);
    }

    /// Combines what the lanes in `to` have so far with that of the lanes `from` reads.
    fn combine_every(&mut self, scan: &Scan, to: Every, from: Operand) {
        let (opcode, condition, kind) = combining(scan.combine);
        let total = scan.total;
        if scan.combine == Combine::IMul {
            let other = self.filled_row(1);
            self.write_every(other, to, from);
            self.multiply_rows(total, other);
            return;
        }
        let needs_same_place = kind.is_float() && self.generation().has_lsc();
        let other = match needs_same_place {
            true => {
                let row = self.row_register();
                self.write_every(row, to, from);
                to.of(row, kind)
            }
            false => from.read_as(kind),
        };
        let mut own = IntelInstruction::whole(
            opcode,
            to.count,
            to.of(total, kind),
            &[other, to.of(total, kind)],
        );
        own.is_updated = true;
        if let Some(condition) = condition {
            const UNUSED: Register = Register::fixed(super::instruction::FLAG, 0, 1);
            own = own.comparing(condition, UNUSED);
        }
        self.push(own);
    }

    /// The products of two rows in the first, from the halves of the second.
    fn multiply_rows(&mut self, total: Register, other: Register) {
        const HALF: u32 = 16;
        let lanes = self.lanes();
        let row = |register| Self::row_operand(register, Type::U32);
        let halves = Self::row_operand(other, Type::U16);
        let [low, high] = [0, 2].map(|byte| {
            let product = self.row_register();
            let operands = [row(total), halves.after(byte)];
            self.push(IntelInstruction::whole(
                Opcode::Mul,
                lanes,
                row(product),
                &operands,
            ));
            product
        });
        let moved = self.row_register();
        self.push(IntelInstruction::whole(
            Opcode::Shl,
            lanes,
            row(moved),
            &[row(high), Operand::word(HALF)],
        ));
        self.push(IntelInstruction::whole(
            Opcode::Add,
            lanes,
            row(total),
            &[row(low), row(moved)],
        ));
    }

    /// Combines each lane's total with those of all before it among `cluster` lanes.
    fn combine_up(&mut self, scan: &Scan, cluster: u8) {
        const EIGHT: u8 = 8;
        let lanes = self.lanes();
        let from = |lane: u8, stride: Stride| {
            Operand::at(scan.total, u16::from(lane) * 4, Type::U32, stride)
        };
        if cluster >= 2 {
            let to = Every {
                first: 1,
                step: 2,
                count: lanes / 2,
            };
            self.combine_every(scan, to, from(0, Stride::every(2)));
        }
        if cluster >= 4 {
            for first in [2, 3] {
                let to = Every {
                    first,
                    step: 4,
                    count: lanes / 4,
                };
                self.combine_every(scan, to, from(1, Stride::every(4)));
            }
        }
        if cluster >= EIGHT {
            for eight in (0..lanes).step_by(EIGHT.into()) {
                let to = Every {
                    first: eight + 4,
                    step: 1,
                    count: 4,
                };
                self.combine_every(scan, to, from(eight + 3, Stride::ONE));
            }
        }
        if cluster > EIGHT {
            let to = Every {
                first: EIGHT,
                step: 1,
                count: EIGHT,
            };
            self.combine_every(scan, to, from(EIGHT - 1, Stride::ONE));
        }
    }

    /// Each lane's total from the lane before it, and nothing for the first.
    fn moved_up(&mut self, scan: &Scan) -> Register {
        let lanes = self.lanes();
        let row = self.filled_row(identity(scan.combine, Width::W32) as u32);
        let from =
            |lane: u8| Operand::at(scan.total, u16::from(lane) * 4, Type::U32, Stride::every(2));
        let odd = Every {
            first: 1,
            step: 2,
            count: lanes / 2,
        };
        self.write_every(row, odd, from(0));
        let mut first = 2;
        while first < lanes {
            let left = (lanes - first) / 2;
            let even = Every {
                first,
                step: 2,
                count: 1 << left.ilog2(),
            };
            self.write_every(row, even, from(first - 1));
            first += even.count * 2;
        }
        row
    }

    fn reduce(&mut self, result: Value, combine: Combine, value: Value, cluster: u32) {
        let lanes = self.lanes();
        if cluster == 1 {
            let register = self.read_vector(value);
            self.keep(result, register);
            return;
        }
        let size = match cluster {
            0 => lanes,
            _ => cluster.min(lanes.into()) as u8,
        };
        let scan = self.start_scan(combine, value);
        self.combine_up(&scan, size);
        let stride = match size == lanes {
            true => Stride::ONE,
            false => Stride::of(size, size, 0),
        };
        let last = u16::from(size - 1) * 4;
        let from = Operand::at(scan.total, last, Type::U32, stride);
        self.end_scan(result, &scan, from);
    }

    /// Has the lanes that are here wait for the rest of their workgroup.
    fn meet_workgroup(&mut self) {
        const SIGNAL: u32 = 4;
        let generation = self.generation();
        let given = Operand::of(self.argument(Argument::header(BARRIER_WORD)), Type::U32);
        let word = if generation.has_lsc() {
            const THREADS: u32 = 0xFF00_0000;
            const IS_ACTIVE: u32 = 1 << 8;
            const BYTE: u32 = 8;
            let threads = self.shared(Opcode::And, &[given, Operand::word(THREADS)]);
            let threads = Operand::of(threads, Type::U32);
            let again = self.shared(Opcode::Shr, &[threads, Operand::word(BYTE)]);
            let both = self.shared(Opcode::Or, &[threads, Operand::of(again, Type::U32)]);
            match generation.is_xe2() {
                true => {
                    let operands = [Operand::of(both, Type::U32), Operand::word(IS_ACTIVE)];
                    self.shared(Opcode::Or, &operands)
                }
                false => both,
            }
        } else {
            let kept = match generation >= Generation::Gfx11 {
                true => 0x7F00_0000,
                false => 0x8F00_0000,
            };
            self.shared(Opcode::And, &[given, Operand::word(kept)])
        };
        let header = self.aligned_register(1);
        let word = word_at(BARRIER_WORD as u16, Operand::of(word, Type::U32));
        self.push(gather(header, [zeroes(header.size), word]));
        self.push(IntelInstruction {
            is_whole: true,
            ..IntelInstruction::send(8, Message::new(Unit::Gateway, SIGNAL), None, header, None)
        });
        if generation.is_xe() {
            self.push(IntelInstruction::sync(function::BARRIER));
            return;
        }
        let told = |stride| Operand::Named {
            number: named::NOTIFICATION,
            byte: 0,
            kind: Type::U32,
            stride,
        };
        self.push(IntelInstruction::whole(
            Opcode::Wait,
            1,
            told(Stride::every(1)),
            &[told(Stride::ONE)],
        ));
    }

    pub(super) fn barrier(&mut self, execution: Option<Scope>, memory: Scope, ordered: Ordered) {
        let [across, down, deep] = self.shader.execution.workgroup;
        let is_compute = self.shader.stage == Stage::Compute;
        let has_others = is_compute && across * down * deep > u32::from(self.lanes());
        let ordered = Ordered {
            shared: ordered.shared && has_others,
            ..ordered
        };
        let is_ordering = ordered.buffers || ordered.images || ordered.shared;
        if is_ordering && memory != Scope::Invocation {
            let is_near = !matches!(memory, Scope::QueueFamily | Scope::Device);
            self.fence(ordered, is_near);
        }
        let is_together = matches!(
            execution,
            Some(Scope::Workgroup | Scope::QueueFamily | Scope::Device)
        );
        if is_together && has_others {
            self.meet_workgroup();
        }
    }

    /// The fragment stops counting, where `condition` holds.
    pub(super) fn demote(&mut self, condition: Option<Value>) {
        let Some(live) = self.live else {
            self.unsupported("fragments given up outside a fragment shader");
            return;
        };
        let mask = condition.map(|condition| self.mask(condition));
        let running = self.running();
        let gone = match mask {
            None => running,
            Some(mask) => self.combine(Opcode::And, &[running, mask].map(flag_bits)),
        };
        self.push(IntelInstruction::whole(
            Opcode::And,
            1,
            flag_bits(live),
            &[flag_bits(live), flag_bits(gone).negated()],
        ));
        self.drop_finished_quads(live);
    }

    /// Starts or ends the part that fragments of one place run in the order of their
    /// primitives: the hardware lets the next in once this thread's colours are out.
    pub(super) fn ordered_part(&mut self, is_start: bool) {
        let opcode = match is_start {
            true => Opcode::SendInOrder,
            false => Opcode::Send,
        };
        let all = Ordered {
            buffers: true,
            images: true,
            ..Ordered::default()
        };
        self.fence_by(opcode, all, true);
    }

    pub(super) fn clock(&mut self, results: Results) {
        const FOUR: u8 = 4;
        let ticks = self.scalar_register(FOUR);
        let now = Operand::Named {
            number: named::TIMESTAMP,
            byte: 0,
            kind: Type::U32,
            stride: Stride::every(1),
        };
        self.push(IntelInstruction::whole(
            Opcode::Mov,
            FOUR,
            Operand::at(ticks, 0, Type::U32, Stride::every(1)),
            &[now],
        ));
        let words = [0, 1].map(|word| Operand::of(ticks.part(word, 1), Type::U32));
        self.keep_words(results, &words);
    }
}
