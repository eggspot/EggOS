//! Runs a program's instructions for the lanes of one group, which all go through the same code
//! and each count the levels they wait for, and watches that nothing is read before the waits
//! say it is there and that every operand is one the encoding has room for.

use super::super::LANES;
use super::super::encode::half_of;
use super::super::instruction::{
    AppleInstruction, Atomic, BitFunction, Combination, Conversion, Field, From, Function,
    MemoryFormat, NAMED, Opcode, Operand, Part, Question, Relation, Sum, small_float, special,
    table,
};
use crate::fold::{double_to_half, half_to_double};
use crate::machine::{Program, Register, Step};

const LANE_COUNT: usize = LANES as usize;
const HALVES: usize = 256;
const UNIFORM_WORDS: usize = 256;
const MOST_STEPS: usize = 2_000_000;
const NOTHING: u32 = 0xDEAD_BEEF;
const MOST_IN_SLOT: usize = 8;

/// The registers and the messages under way of one lane.
#[derive(Debug, Clone)]
struct LaneState {
    halves: Vec<u16>,
    nesting: u16,
    /// By half, the slots something under way writes it in.
    under_way: [u8; HALVES],
}

pub(super) struct Group<'a> {
    /// Global memory, whose addresses all have `high` above them.
    pub memory: &'a mut [u8],
    pub high: u32,
    uniforms: Vec<u32>,
    scratch: Vec<Vec<u8>>,
    shared: Vec<u8>,
    lanes: Vec<LaneState>,
    running: Vec<bool>,
    messages: [usize; 2],
    stack_stores: u8,
    has_stack: bool,
}

fn holds<T: PartialOrd>(relation: Relation, a: &T, b: &T) -> bool {
    match relation {
        Relation::Equal | Relation::FloatEqual => a == b,
        Relation::Below | Relation::Less | Relation::FloatLess | Relation::FloatLeast => a < b,
        Relation::Above | Relation::Greater | Relation::FloatMost => a > b,
        Relation::FloatLessEqual => a <= b,
    }
}

fn changed(atomic: Atomic, old: u32, given: &[u32]) -> u32 {
    let new = given[0];
    let (signed_old, signed_new) = (old as i32, new as i32);
    match atomic {
        Atomic::Add => old.wrapping_add(new),
        Atomic::Exchange => new,
        Atomic::ExchangeIf if old == given[1] => new,
        Atomic::ExchangeIf => old,
        Atomic::Least => old.min(new),
        Atomic::Most => old.max(new),
        Atomic::LeastSigned => signed_old.min(signed_new) as u32,
        Atomic::MostSigned => signed_old.max(signed_new) as u32,
        Atomic::And => old & new,
        Atomic::Or => old | new,
        Atomic::Xor => old ^ new,
    }
}

fn combined(combination: Combination, a: u32, b: u32) -> u32 {
    let float = |word: u32| f32::from_bits(word);
    match combination {
        Combination::And => a & b,
        Combination::Or => a | b,
        Combination::Xor => a ^ b,
        Combination::Add => a.wrapping_add(b),
        Combination::Least => a.min(b),
        Combination::Most => a.max(b),
        Combination::LeastSigned => (a as i32).min(b as i32) as u32,
        Combination::MostSigned => (a as i32).max(b as i32) as u32,
        Combination::FloatAdd => (float(a) + float(b)).to_bits(),
        Combination::FloatMultiply => (float(a) * float(b)).to_bits(),
    }
}

const fn nothing_of(combination: Combination) -> u32 {
    match combination {
        Combination::And | Combination::Least => u32::MAX,
        Combination::LeastSigned => i32::MAX as u32,
        Combination::MostSigned => i32::MIN as u32,
        Combination::FloatMultiply => 1f32.to_bits(),
        _ => 0,
    }
}

fn function_of(function: Function, x: f64) -> f64 {
    use std::f64::consts::FRAC_PI_2;
    match function {
        Function::Floor => x.floor(),
        Function::Ceiling => x.ceil(),
        Function::Truncate => x.trunc(),
        Function::RoundEven => x.round_ties_even(),
        Function::Reciprocal => x.recip(),
        Function::InverseRoot => x.sqrt().recip(),
        Function::RootFactor if x == 0.0 => 1.0,
        Function::RootFactor => x.sqrt().recip(),
        Function::Exponential => x.exp2(),
        Function::Logarithm => x.log2(),
        Function::SinePlace if x <= 1.0 => x,
        Function::SinePlace if x <= 3.0 => 2.0 - x,
        Function::SinePlace => x - 4.0,
        Function::SineOverPlace if x == 0.0 => FRAC_PI_2,
        Function::SineOverPlace => (x * FRAC_PI_2).sin() / x,
        Function::ChangeAcross | Function::ChangeDown => panic!("{function:?} needs a quad"),
    }
}

const fn bytes_of(format: MemoryFormat) -> usize {
    match format {
        MemoryFormat::Whole8 => 1,
        MemoryFormat::Whole16 => 2,
        _ => 4,
    }
}

impl<'a> Group<'a> {
    pub(super) fn new(
        (memory, high): (&'a mut [u8], u32),
        mut uniforms: Vec<u32>,
        scratch_bytes: u32,
        shared_bytes: u32,
    ) -> Self {
        uniforms.resize(UNIFORM_WORDS, NOTHING);
        let lane = LaneState {
            halves: vec![0xDEAD; HALVES],
            nesting: 0,
            under_way: [0; HALVES],
        };
        Self {
            memory,
            high,
            uniforms,
            scratch: vec![vec![0; scratch_bytes as usize]; LANE_COUNT],
            shared: vec![0; shared_bytes as usize],
            lanes: vec![lane; LANE_COUNT],
            running: vec![true; LANE_COUNT],
            messages: [0; 2],
            stack_stores: 0,
            has_stack: false,
        }
    }

    fn who_runs(&mut self) {
        self.running = self.lanes.iter().map(|lane| lane.nesting == 0).collect();
    }

    /// Runs the program until it stops.
    pub(super) fn run(&mut self, program: &Program<AppleInstruction>) {
        let (mut block, mut step) = (0, 0);
        for _ in 0..MOST_STEPS {
            while step == program.blocks[block].steps.len() {
                (block, step) = (block + 1, 0);
            }
            let Step::Own(own) = &program.blocks[block].steps[step] else {
                panic!("moves are left");
            };
            step += 1;
            let group: Vec<usize> = (0..LANE_COUNT).filter(|&lane| self.running[lane]).collect();
            self.watch(own, &group);
            let any = !group.is_empty();
            match own.opcode {
                Opcode::Stop => {
                    assert_eq!(group.len(), LANE_COUNT, "every lane is back at the end");
                    return;
                }
                Opcode::JumpWhenAny | Opcode::JumpWhenNone => {
                    if any == (own.opcode == Opcode::JumpWhenAny) {
                        let goal = own.goal.expect("a jump goes somewhere") as usize;
                        (block, step) = (goal, 0);
                    }
                }
                _ if self.changes_flow(own) => {}
                _ => self.compute(own, &group),
            }
        }
        panic!("the program does not end");
    }

    /// Runs an instruction that says which lanes run; whether it is one.
    fn changes_flow(&mut self, own: &AppleInstruction) -> bool {
        let answers: Vec<bool> = match own.opcode {
            Opcode::If(question) | Opcode::While(question) => (0..LANE_COUNT)
                .map(|lane| self.running[lane] && self.answer(question, &own.operands, lane))
                .collect(),
            _ => vec![true; LANE_COUNT],
        };
        for (lane, answer) in answers.into_iter().enumerate() {
            let is_running = self.running[lane];
            let nesting = &mut self.lanes[lane].nesting;
            *nesting = match (own.opcode, *nesting) {
                (Opcode::If(_) | Opcode::While(_), 0) => u16::from(!answer),
                (Opcode::If(_), waited) => waited + 1,
                (Opcode::While(_), waited) => waited,
                (Opcode::Else, 0) => 1,
                (Opcode::Else, 1) => 0,
                (Opcode::Else, waited) => waited,
                (Opcode::Pop(levels), waited) => waited.saturating_sub(levels.into()),
                (Opcode::SetNesting(levels), _) if is_running => levels.into(),
                (Opcode::SetNesting(_), waited) => waited,
                _ => return false,
            };
        }
        if !matches!(own.opcode, Opcode::SetNesting(_)) {
            self.who_runs();
        }
        true
    }

    fn halves_of(register: Register) -> std::ops::Range<usize> {
        let first = usize::from(half_of(register));
        let count = match register.file {
            NAMED => 1,
            _ => usize::from(register.size) * 2,
        };
        first..first + count
    }

    /// Fails where an instruction reads or writes what is still under way, and notes what it
    /// starts itself.
    fn watch(&mut self, own: &AppleInstruction, group: &[usize]) {
        if let Opcode::Wait(slot) = own.opcode {
            self.messages[usize::from(slot)] = 0;
            self.stack_stores &= !(1 << slot);
            for lane in &mut self.lanes {
                for mask in &mut lane.under_way {
                    *mask &= !(1 << slot);
                }
            }
            return;
        }
        let given = own.operands.iter().filter_map(|operand| operand.register());
        let named: Vec<Register> = given.chain(own.result).collect();
        let is_message = own.opcode.is_message();
        for &lane in group {
            let under_way = &mut self.lanes[lane].under_way;
            for half in named.iter().flat_map(|&register| Self::halves_of(register)) {
                assert_eq!(under_way[half], 0, "{own:?} names half {half}");
            }
            if is_message {
                for half in own.result.into_iter().flat_map(Self::halves_of) {
                    under_way[half] = 1 << own.slot;
                }
            }
        }
        if let Opcode::LoadStack(_) = own.opcode {
            assert_eq!(self.stack_stores, 0, "{own:?} comes too early");
        }
        if is_message {
            let messages = &mut self.messages[usize::from(own.slot)];
            *messages += 1;
            assert!(*messages <= MOST_IN_SLOT, "{own:?} is one too many");
        }
        if let Opcode::StoreStack(_) = own.opcode {
            self.stack_stores |= 1 << own.slot;
        }
    }

    /// Fails where an operand is one the encoding has no room for.
    fn check(own: &AppleInstruction) {
        const LAST_NUMBER: u32 = 255;
        const LAST_INDEX: u32 = 0xFFFF;
        const NAMED_BASES: u16 = 128;
        let is_access = matches!(
            own.opcode,
            Opcode::Load(..)
                | Opcode::Store(..)
                | Opcode::Atomic(_)
                | Opcode::LoadStack(_)
                | Opcode::StoreStack(_)
        );
        let has_message_operands = is_access
            || matches!(
                own.opcode,
                Opcode::LoadShared(_)
                    | Opcode::StoreShared(_)
                    | Opcode::AtomicShared(_)
                    | Opcode::Ballot(_)
                    | Opcode::Combine { .. }
                    | Opcode::Shuffle { .. }
            );
        for operand in &own.operands {
            match operand.from {
                From::Bits(bits) if is_access => assert!(bits <= LAST_INDEX, "{own:?}"),
                From::Bits(bits) => assert!(bits <= LAST_NUMBER, "{own:?}"),
                From::Float(bits) => assert!(small_float(bits).is_some(), "{own:?}"),
                From::Word(_) => assert!(!has_message_operands, "{own:?} takes no uniform"),
                From::Pair(place) => {
                    assert!(is_access && place.is_multiple_of(2), "{own:?}");
                    assert!(place < NAMED_BASES, "{own:?} is too far on");
                }
                From::Register(_) => {}
            }
        }
        let is_wide_sum = matches!(own.opcode, Opcode::Add(_) | Opcode::MultiplyAdd(_));
        let given = own.operands.iter().filter_map(|operand| operand.register());
        for register in given.chain(own.result) {
            let is_pair = register.size == 2 && is_wide_sum;
            assert!(!is_pair || half_of(register) % 4 == 0, "{own:?}");
        }
        if let Some(base) = own.operands.iter().rev().nth(1)
            && matches!(
                own.opcode,
                Opcode::Load(..) | Opcode::Store(..) | Opcode::Atomic(_)
            )
            && let Some(register) = base.register()
        {
            assert_eq!(register.size, 2, "{own:?}");
            assert_eq!(half_of(register) % 4, 0, "{own:?}");
        }
    }

    fn held_word(&self, lane: usize, register: Register, at: usize) -> u32 {
        let first = usize::from(half_of(register)) + at * 2;
        let halves = &self.lanes[lane].halves;
        u32::from(halves[first]) | u32::from(halves[first + 1]) << 16
    }

    /// The bits of an operand, a half where it names one.
    fn word(&self, operand: Operand, lane: usize, at: usize) -> u32 {
        let word = match operand.from {
            From::Bits(bits) | From::Float(bits) => return bits,
            From::Word(place) => self.uniforms[usize::from(place)],
            From::Pair(place) => self.uniforms[usize::from(place) + at],
            From::Register(register) if register.file == NAMED => {
                let half = usize::from(half_of(register));
                return self.lanes[lane].halves[half].into();
            }
            From::Register(register) => self.held_word(lane, register, at),
        };
        match operand.part {
            Part::Whole => word,
            Part::Low => word & 0xFFFF,
            Part::High => word >> 16,
        }
    }

    /// A whole number of an addition, as wide as those can be.
    fn addend(&self, operand: Operand, lane: usize) -> u64 {
        let is_pair = operand
            .register()
            .is_some_and(|register| register.size == 2);
        let low = self.word(operand, lane, 0);
        if is_pair && operand.part == Part::Whole {
            return u64::from(self.word(operand, lane, 1)) << 32 | u64::from(low);
        }
        let is_number = matches!(operand.from, From::Bits(_));
        match (operand.is_signed && !is_number, operand.part) {
            (false, _) => low.into(),
            (true, Part::Whole) => i64::from(low as i32) as u64,
            (true, _) => i64::from(low as u16 as i16) as u64,
        }
    }

    fn float(&self, operand: Operand, lane: usize) -> f64 {
        let word = self.word(operand, lane, 0);
        let is_half = operand.part != Part::Whole && !matches!(operand.from, From::Float(_));
        let mut number = match is_half {
            true => half_to_double(word as u16),
            false => f64::from(f32::from_bits(word)),
        };
        if operand.is_absolute {
            number = number.abs();
        }
        if operand.is_negated { -number } else { number }
    }

    fn answer(&self, question: Question, operands: &[Operand], lane: usize) -> bool {
        let relation = question.relation;
        let is_so = if relation.is_float() {
            let [a, b] = [0, 1].map(|at| self.float(operands[at], lane));
            let is_by_default =
                b.is_nan() && matches!(relation, Relation::FloatLeast | Relation::FloatMost);
            holds(relation, &a, &b) || is_by_default
        } else {
            let [a, b] = [0, 1].map(|at| self.word(operands[at], lane, 0));
            match relation.is_signed() {
                true => holds(relation, &(a as i32), &(b as i32)),
                false => holds(relation, &a, &b),
            }
        };
        is_so != question.is_inverted
    }

    /// Runs what gives results or changes memory for the lanes of `group`.
    fn compute(&mut self, own: &AppleInstruction, group: &[usize]) {
        Self::check(own);
        match own.opcode {
            Opcode::Wait(_) | Opcode::Fence(_) | Opcode::MeetWorkgroup => return,
            Opcode::TakeStack => {
                let words = self.scratch[0].len().div_ceil(4);
                assert!(own.immediate as usize >= words, "{own:?} takes too little");
                self.has_stack = true;
                return;
            }
            _ => {}
        }
        if self.touch_memory(own, group) {
            return;
        }
        let given: Vec<Vec<u32>> = group
            .iter()
            .map(|&lane| self.given(own, lane, group))
            .collect();
        for (&lane, words) in group.iter().zip(given) {
            self.take(own, lane, &words);
        }
    }

    fn take(&mut self, own: &AppleInstruction, lane: usize, words: &[u32]) {
        let register = own.result.expect("a register for the result");
        assert_eq!(words.len(), usize::from(register.size), "{own:?}");
        let first = usize::from(half_of(register));
        let halves = &mut self.lanes[lane].halves;
        for (at, &word) in (first..).step_by(2).zip(words) {
            halves[at] = word as u16;
            if !own.is_half_result && register.file != NAMED {
                halves[at + 1] = (word >> 16) as u16;
            }
        }
    }

    fn given(&self, own: &AppleInstruction, lane: usize, group: &[usize]) -> Vec<u32> {
        let operand = |place: usize| own.operands[place];
        let whole = |place: usize| self.word(operand(place), lane, 0);
        let float = |place: usize| self.float(operand(place), lane);
        let of_float = |number: f64| {
            let number = match own.is_clamped {
                true if number.is_nan() => 0.0,
                true => number.clamp(0.0, 1.0),
                false => number,
            };
            match own.is_half_result {
                true => double_to_half(number).into(),
                false => (number as f32).to_bits(),
            }
        };
        let is_wide = own.result.is_some_and(|result| result.size == 2);
        let of_sum = |number: u64| match is_wide {
            true => vec![number as u32, (number >> 32) as u32],
            false => vec![number as u32],
        };
        vec![match own.opcode {
            Opcode::MoveImmediate => own.immediate,
            Opcode::Logic(bits) => {
                let (a, b) = (whole(0), whole(1));
                let cases = [!a & !b, a & !b, !a & b, a & b];
                let set = cases.iter().enumerate();
                let set = set.filter(|(case, _)| bits >> case & 1 != 0);
                set.fold(0, |word, (_, case)| word | case)
            }
            Opcode::Sum(sum) => {
                let is_half = |place: usize| operand(place).part != Part::Whole;
                assert!(!own.is_of_halves() || own.is_half_result, "{own:?}");
                match sum {
                    Sum::Add => of_float(float(0) + float(1)),
                    Sum::Multiply => of_float(float(0) * float(1)),
                    Sum::MultiplyAdd if is_half(0) => of_float(float(0) * float(1) + float(2)),
                    Sum::MultiplyAdd => {
                        let [a, b, c] = [0, 1, 2].map(|place| float(place) as f32);
                        of_float(a.mul_add(b, c).into())
                    }
                }
            }
            Opcode::Function(function) => of_float(function_of(function, float(0))),
            Opcode::Add(by) => {
                let [a, b] = [0, 1].map(|place| self.addend(operand(place), lane));
                let b = b << by;
                return of_sum(match operand(1).is_negated {
                    true => a.wrapping_sub(b),
                    false => a.wrapping_add(b),
                });
            }
            Opcode::MultiplyAdd(by) => {
                let [a, b, c] = [0, 1, 2].map(|place| self.addend(operand(place), lane));
                let (product, c) = (a.wrapping_mul(b), c << by);
                return of_sum(match operand(2).is_negated {
                    true => product.wrapping_sub(c),
                    false => product.wrapping_add(c),
                });
            }
            Opcode::Field(field) => match field {
                Field::Insert => {
                    assert_eq!(whole(0), 0, "{own:?} puts bits over others");
                    assert!(whole(2) < 32, "{own:?} moves too far");
                    whole(1) << whole(2)
                }
                Field::Extract(count) => {
                    assert_eq!(whole(0), 0, "{own:?} puts bits over others");
                    assert!(whole(2) < 32, "{own:?} moves too far");
                    let moved = whole(1) >> whole(2);
                    match count {
                        0 => moved,
                        count => moved & ((1 << count) - 1),
                    }
                }
                Field::ShiftSigned => {
                    assert!(whole(1) < 32, "{own:?} moves too far");
                    (whole(0) as i32 >> whole(1)) as u32
                }
            },
            Opcode::Choose(relation) => {
                let is_so = self.answer(Question::is(relation), &own.operands, lane);
                whole(if is_so { 2 } else { 3 })
            }
            Opcode::Bits(function) => match function {
                BitFunction::Reverse => whole(0).reverse_bits(),
                BitFunction::Count => whole(0).count_ones(),
                BitFunction::Highest => whole(0).checked_ilog2().unwrap_or(u32::MAX),
            },
            Opcode::Convert(conversion) => match conversion {
                Conversion::ToSigned => float(0) as i32 as u32,
                Conversion::ToUnsigned => float(0) as u32,
                Conversion::FromSigned => of_float((whole(0) as i32).into()),
                Conversion::FromUnsigned => of_float(whole(0).into()),
            },
            Opcode::Ballot(question) => {
                let voters = group.iter();
                let voters = voters.filter(|&&one| self.answer(question, &own.operands, one));
                voters.fold(0, |ballot, one| ballot | 1 << one)
            }
            Opcode::Combine {
                combination,
                is_quad,
                is_before,
            } => {
                let takes_part = |other: usize| {
                    (!is_quad || other / 4 == lane / 4) && (!is_before || other < lane)
                };
                let others = group.iter().filter(|&&other| takes_part(other));
                let words = others.map(|&other| self.word(operand(0), other, 0));
                words.fold(nothing_of(combination), |total, word| {
                    combined(combination, total, word)
                })
            }
            Opcode::Shuffle { is_quad, is_apart } => {
                let quad = lane & !3..(lane & !3) + 4;
                let named = quad.map(|one| match (operand(1).from, group.contains(&one)) {
                    (From::Bits(number), _) => number as usize,
                    _ => self.word(operand(1), one, 0) as usize,
                });
                let named = named.fold(0, |all, one| all | one);
                let other = match (is_quad, is_apart) {
                    (true, false) => lane & !3 | named & 3,
                    (false, false) => named & (LANE_COUNT - 1),
                    (_, true) => lane ^ named,
                };
                match group.contains(&other) {
                    true => self.word(operand(0), other, 0),
                    false => NOTHING,
                }
            }
            Opcode::Special(number) => match number {
                special::LANE | special::LOCAL_INDEX | special::LOCAL_PLACE => lane as u32,
                special::LANES_BEFORE => group.iter().filter(|&&other| other < lane).count() as u32,
                special::SUBGROUP | 0..=2 | 49 | 50 => 0,
                other => panic!("a compute shader has no {other}"),
            },
            other => panic!("a compute shader has no {other:?}"),
        }]
    }

    /// Runs an instruction that loads or stores; whether it is one.
    fn touch_memory(&mut self, own: &AppleInstruction, group: &[usize]) -> bool {
        let (format, first) = match own.opcode {
            Opcode::Load(format, _) | Opcode::LoadShared(format) | Opcode::LoadStack(format) => {
                (format, 0)
            }
            Opcode::Store(format, _) | Opcode::StoreShared(format) | Opcode::StoreStack(format) => {
                (format, 1)
            }
            Opcode::Atomic(_) | Opcode::AtomicShared(_) => (MemoryFormat::Whole32, 1),
            _ => return false,
        };
        let atomic = match own.opcode {
            Opcode::Atomic(atomic) | Opcode::AtomicShared(atomic) => Some(atomic),
            _ => None,
        };
        let is_small = bytes_of(format) < 4;
        let is_half = own.is_half_result || first == 1 && own.operands[0].part != Part::Whole;
        assert_eq!(is_small, is_half, "{own:?}");
        for &lane in group {
            let at = self.place(own, lane, bytes_of(format));
            if let Some(atomic) = atomic {
                let old = self.load(own, lane, at, 4)[0];
                let given = self.data(own, lane);
                let new = changed(atomic, old, &given);
                self.store(own, lane, at, 4, &[new]);
                self.take(own, lane, &[old]);
            } else if first == 0 {
                let words = own.result.map_or(1, |result| result.size.into());
                let bytes = bytes_of(format) * words;
                let loaded = self.load(own, lane, at, bytes);
                self.take(own, lane, &loaded);
            } else {
                let words = self.data(own, lane);
                let bytes = bytes_of(format) * words.len();
                self.store(own, lane, at, bytes, &words);
            }
        }
        true
    }

    fn data(&self, own: &AppleInstruction, lane: usize) -> Vec<u32> {
        let operand = own.operands[0];
        let size = operand.register().map_or(1, |register| register.size);
        (0..usize::from(size))
            .map(|at| self.word(operand, lane, at))
            .collect()
    }

    /// The byte an access starts at.
    fn place(&self, own: &AppleInstruction, lane: usize, bytes: usize) -> usize {
        let last = own.operands[own.operands.len() - 1];
        let place = match own.opcode {
            Opcode::LoadShared(_) | Opcode::StoreShared(_) | Opcode::AtomicShared(_) => {
                assert!(last.part == Part::Low || last == Operand::ZERO, "{own:?}");
                self.word(last, lane, 0) as usize
            }
            Opcode::LoadStack(_) | Opcode::StoreStack(_) => {
                assert!(self.has_stack, "{own:?} without a stack");
                self.word(last, lane, 0) as usize
            }
            _ => {
                let by = match own.opcode {
                    Opcode::Load(_, by) | Opcode::Store(_, by) => by,
                    _ => 0,
                };
                let base = own.operands[own.operands.len() - 2];
                let [low, high] = [0, 1].map(|at| u64::from(self.word(base, lane, at)));
                let index = self.addend(last, lane) << by;
                let more = index.wrapping_mul(bytes as u64);
                let place = (high << 32 | low).wrapping_add(more);
                assert_eq!((place >> 32) as u32, self.high, "{own:?} at {place:#x}");
                place as u32 as usize
            }
        };
        assert!(place.is_multiple_of(bytes), "{own:?} at {place:#x}");
        place
    }

    fn bytes_in(&mut self, own: &AppleInstruction, lane: usize) -> &mut [u8] {
        match own.opcode {
            Opcode::LoadShared(_) | Opcode::StoreShared(_) | Opcode::AtomicShared(_) => {
                &mut self.shared
            }
            Opcode::LoadStack(_) | Opcode::StoreStack(_) => &mut self.scratch[lane],
            _ => self.memory,
        }
    }

    fn load(&mut self, own: &AppleInstruction, lane: usize, at: usize, bytes: usize) -> Vec<u32> {
        self.bytes_in(own, lane)[at..at + bytes]
            .chunks(4)
            .map(|chunk| {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                u32::from_le_bytes(word)
            })
            .collect()
    }

    fn store(
        &mut self,
        own: &AppleInstruction,
        lane: usize,
        at: usize,
        bytes: usize,
        words: &[u32],
    ) {
        let given: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.bytes_in(own, lane)[at..at + bytes].copy_from_slice(&given[..bytes]);
    }
}

/// The tables of two bits name the cases in the order the simulator goes through them.
#[test]
fn a_table_has_a_bit_for_each_case() {
    let first_is_set = |case: usize| case & 1 != 0;
    for case in 0..4 {
        assert_eq!(table::FIRST >> case & 1 != 0, first_is_set(case));
        assert_eq!(table::AND >> case & 1 != 0, case == 3);
        assert_eq!(table::OR >> case & 1 != 0, case != 0);
    }
}
