//! Runs a program's instructions for the lanes of one wave, each with its own place in the
//! program, and watches that nothing is read before the waits say it is there.

use super::super::Generation;
use super::super::encode::{float_number, holds_whole};
use super::super::instruction::{
    ADDRESS, AdrenoInstruction, Atomic, Compared, Condition, From, Function, HALVED_WORDS, Memory,
    Opcode, Operand, PREDICATE, Partner, Rounding, SHARED, Three, Two, Type, VECTOR, Voters,
};
use crate::fold::{double_to_half, half_to_double};
use crate::machine::{Program, Register, Step};

const VECTOR_UNITS: usize = 256;
const SHARED_UNITS: usize = 32;
const NAMED_UNITS: usize = 4;
const UNITS: usize = VECTOR_UNITS + SHARED_UNITS + 2 * NAMED_UNITS;
const CONSTANT_WORDS: usize = 512;
const MOST_STEPS: usize = 4_000_000;
const NOTHING: u32 = 0xDEAD_BEEF;

/// Where a lane is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    Runs(usize, usize),
    Ended,
}

/// What is under way in one unit.
#[derive(Debug, Clone, Copy, Default)]
struct UnderWay {
    /// When arithmetic can read it, and when everything else can.
    quick: u64,
    others: u64,
    is_slow: bool,
    is_far: bool,
    is_read: bool,
}

struct Watch {
    now: u64,
    units: Vec<UnderWay>,
}

pub(super) struct Wave<'a> {
    /// Global memory, whose addresses all have `high` above them.
    pub memory: &'a mut [u8],
    pub high: u32,
    pub generation: Generation,
    constants: Vec<u32>,
    scratch: Vec<Vec<u8>>,
    shared_memory: Vec<u8>,
    /// By lane and register.
    vectors: Vec<Vec<u32>>,
    shared: Vec<u32>,
    truths: Vec<[bool; NAMED_UNITS]>,
    indexes: Vec<i16>,
    lanes: Vec<Lane>,
    watches: Vec<Watch>,
}

fn units_of(register: Register) -> std::ops::Range<usize> {
    let start = match register.file {
        VECTOR => 0,
        SHARED => VECTOR_UNITS,
        PREDICATE => VECTOR_UNITS + SHARED_UNITS,
        ADDRESS => VECTOR_UNITS + SHARED_UNITS + NAMED_UNITS,
        other => panic!("no file {other}"),
    };
    let first = start + usize::from(register.at());
    first..first + usize::from(register.size)
}

fn holds<T: PartialOrd>(condition: Condition, a: &T, b: &T) -> bool {
    match condition {
        Condition::Less => a < b,
        Condition::LessEqual => a <= b,
        Condition::Greater => a > b,
        Condition::GreaterEqual => a >= b,
        Condition::Equal => a == b,
        Condition::NotEqual => a != b,
    }
}

/// The smaller or greater of two numbers, and the number where one isn't.
fn extreme(a: f64, b: f64, is_least: bool) -> f64 {
    match (a.is_nan(), b.is_nan(), is_least) {
        (true, ..) => b,
        (_, true, _) => a,
        (_, _, true) => a.min(b),
        _ => a.max(b),
    }
}

fn function_of(function: Function, x: f32) -> f32 {
    match function {
        Function::Reciprocal => x.recip(),
        Function::InverseSquareRoot => x.sqrt().recip(),
        Function::Logarithm => x.log2(),
        Function::Exponential => x.exp2(),
        Function::Sine => x.sin(),
        Function::Cosine => x.cos(),
        Function::SquareRoot => x.sqrt(),
    }
}

/// A float as the bits of a word or a half.
fn float_word(number: f64, is_half: bool) -> u32 {
    match is_half {
        true => double_to_half(number).into(),
        false => (number as f32).to_bits(),
    }
}

fn converted(word: u32, from: Type, to: Type, rounding: Rounding) -> u32 {
    let is_float = |kind: Type| matches!(kind, Type::F16 | Type::F32);
    let number = match from {
        Type::F16 => half_to_double(word as u16),
        Type::F32 => f64::from(f32::from_bits(word)),
        Type::U16 => f64::from(word as u16),
        Type::S16 => f64::from(word as u16 as i16),
        Type::S32 => f64::from(word as i32),
        Type::U32 => f64::from(word),
        Type::U8 => f64::from(word as u8),
    };
    if is_float(to) {
        assert_eq!(rounding, Rounding::Nearest, "a float that is not cut off");
        return float_word(number, to == Type::F16);
    }
    assert_eq!(rounding, Rounding::ToZero, "a whole number that is cut off");
    match to {
        Type::S32 => number as i32 as u32,
        Type::U16 => (number as u16).into(),
        Type::S16 => (number as i16 as u16).into(),
        _ => number as u32,
    }
}

fn changed(atomic: Atomic, kind: Type, old: u64, data: &[u64]) -> u64 {
    let signed = |number: u64| i64::from(number as u32 as i32);
    let is_less = match kind {
        Type::S32 => signed(old) < signed(data[0]),
        _ => old < data[0],
    };
    match atomic {
        Atomic::Add => old.wrapping_add(data[0]),
        Atomic::Exchange => data[0],
        Atomic::ExchangeIf if old == data[1] => data[0],
        Atomic::ExchangeIf => old,
        Atomic::Least => {
            if is_less {
                old
            } else {
                data[0]
            }
        }
        Atomic::Most => {
            if is_less {
                data[0]
            } else {
                old
            }
        }
        Atomic::And => old & data[0],
        Atomic::Or => old | data[0],
        Atomic::Xor => old ^ data[0],
    }
}

const fn bytes_of(kind: Type) -> usize {
    match kind {
        Type::U8 => 1,
        Type::U16 | Type::S16 | Type::F16 => 2,
        _ => 4,
    }
}

impl<'a> Wave<'a> {
    pub(super) fn new(
        (memory, high): (&'a mut [u8], u32),
        (generation, lanes): (Generation, usize),
        mut constants: Vec<u32>,
        scratch_bytes: u32,
        shared_bytes: u32,
    ) -> Self {
        constants.resize(CONSTANT_WORDS, NOTHING);
        let watch = || Watch {
            now: 0,
            units: vec![UnderWay::default(); UNITS],
        };
        Self {
            memory,
            high,
            generation,
            constants,
            scratch: vec![vec![0; scratch_bytes as usize]; lanes],
            shared_memory: vec![0; shared_bytes as usize],
            vectors: vec![vec![NOTHING; VECTOR_UNITS]; lanes],
            shared: vec![NOTHING; SHARED_UNITS],
            truths: vec![[false; NAMED_UNITS]; lanes],
            indexes: vec![0; lanes],
            lanes: vec![Lane::Runs(0, 0); lanes],
            watches: (0..lanes).map(|_| watch()).collect(),
        }
    }

    /// Gives each lane its place in the workgroup, from register `first` on.
    pub(super) fn put_places(&mut self, first: u8) {
        for (lane, vectors) in (0..).zip(&mut self.vectors) {
            let first = usize::from(first);
            vectors[first..first + 3].copy_from_slice(&[lane, 0, 0]);
        }
    }

    /// Runs the program until every lane has ended, those at the lowest place first.
    pub(super) fn run(&mut self, program: &Program<AdrenoInstruction>) {
        for _ in 0..MOST_STEPS {
            for lane in &mut self.lanes {
                if let Lane::Runs(block, step) = lane {
                    while *step == program.blocks[*block].steps.len() {
                        (*block, *step) = (*block + 1, 0);
                    }
                }
            }
            let next = self.lanes.iter().filter_map(|lane| match *lane {
                Lane::Runs(block, step) => Some((block, step)),
                Lane::Ended => None,
            });
            let Some((block, step)) = next.min() else {
                return;
            };
            let group: Vec<usize> = (0..self.lanes.len())
                .filter(|&lane| self.lanes[lane] == Lane::Runs(block, step))
                .collect();
            let Step::Own(own) = &program.blocks[block].steps[step] else {
                panic!("moves are left");
            };
            self.watch(own, &group);
            for &lane in &group {
                self.lanes[lane] = Lane::Runs(block, step + 1);
            }
            match own.opcode.is_jump() {
                true => self.jump(program, own, &group),
                false => self.compute(own, &group),
            }
        }
        panic!("the program does not end");
    }

    fn jump(
        &mut self,
        program: &Program<AdrenoInstruction>,
        own: &AdrenoInstruction,
        group: &[usize],
    ) {
        let leaving: Vec<usize> = match own.opcode {
            Opcode::End => {
                for &lane in group {
                    self.lanes[lane] = Lane::Ended;
                }
                return;
            }
            Opcode::EndOnce => return,
            Opcode::LeaveOne | Opcode::StartOnce => group[1..].to_vec(),
            Opcode::JumpWhere {
                voters,
                is_inverted,
            } => {
                let is_so = |lane: &usize| self.truths[*lane][0] != is_inverted;
                let all_go = match voters {
                    Voters::Each => None,
                    Voters::Any => Some(group.iter().any(is_so)),
                    Voters::All => Some(group.iter().all(is_so)),
                };
                match all_go {
                    Some(true) => group.to_vec(),
                    Some(false) => Vec::new(),
                    None => group.iter().copied().filter(is_so).collect(),
                }
            }
            _ => group.to_vec(),
        };
        let goal = own.goal.expect("a jump goes somewhere") as usize;
        let first = program.blocks[goal..]
            .iter()
            .find_map(|block| block.steps.first());
        let is_met = matches!(first, Some(Step::Own(own)) if own.waits.is_met);
        assert!(is_met, "lanes cannot join at block {goal}");
        for lane in leaving {
            self.lanes[lane] = Lane::Runs(goal, 0);
        }
    }

    /// Fails where an instruction reads or writes what is still under way, and notes what it
    /// starts itself.
    fn watch(&mut self, own: &AdrenoInstruction, group: &[usize]) {
        let (quick, others, late) = match self.generation {
            Generation::Adreno6 | Generation::Adreno6Late => (4, 7, 2),
            _ => (3, 6, 1),
        };
        let opcode = own.opcode;
        let is_message = opcode.is_message();
        assert!(!(is_message && own.waits.for_slow), "{own:?} cannot wait");
        let changes_data = |place: usize| {
            opcode == Opcode::Swap || matches!(opcode, Opcode::ChangeTexel(..)) && place == 2
        };
        let is_sum = |place: usize| {
            let takes_late = matches!(opcode, Opcode::Three(three)
                if three != Three::Select && three != Three::ShiftRightAnd);
            takes_late && place == 2
        };
        for &lane in group {
            let watch = &mut self.watches[lane];
            for unit in &mut watch.units {
                if own.waits.for_slow {
                    unit.is_slow = false;
                    unit.is_read = false;
                }
                unit.is_far &= !own.waits.for_far;
            }
            for (place, operand) in own.operands.iter().enumerate() {
                let Some(register) = operand.register() else {
                    continue;
                };
                let early = if is_sum(place) { late } else { 0 };
                for at in units_of(register) {
                    let unit = &mut watch.units[at];
                    assert!(!unit.is_slow && !unit.is_far, "{own:?} reads unit {at}");
                    let ready = match opcode.is_quick() {
                        true => unit.quick.saturating_sub(early),
                        false => unit.others,
                    };
                    let is_ready = ready <= watch.now || opcode == Opcode::End;
                    assert!(is_ready, "{own:?} reads {at} early");
                    unit.is_read |= !opcode.is_quick() && !opcode.is_jump();
                }
            }
            let changed = own.operands.iter().enumerate();
            let changed = changed.filter(|(place, _)| changes_data(*place));
            let changed = changed.filter_map(|(_, operand)| operand.register());
            for register in own.result.into_iter().chain(changed) {
                let is_far = opcode.is_far();
                let is_slow = !is_far && (!opcode.is_quick() || register.file == SHARED);
                for at in units_of(register) {
                    let unit = watch.units[at];
                    let is_own = own.result != Some(register);
                    let is_free = !unit.is_slow && !unit.is_far && (!unit.is_read || is_own);
                    assert!(is_free, "{own:?} writes unit {at}");
                    let after = |cycles: u64| if opcode.is_quick() { cycles } else { 0 };
                    watch.units[at] = UnderWay {
                        quick: watch.now + after(quick),
                        others: watch.now + after(others),
                        is_slow,
                        is_far,
                        is_read: false,
                    };
                }
            }
            let more = if let Opcode::Nothing(more) = opcode {
                more
            } else {
                own.waits.rest
            };
            watch.now += u64::from(more) + 1;
        }
    }

    /// Fails where an operand is one the encoding has no room for.
    fn check(own: &AdrenoInstruction) {
        let is_two = matches!(own.opcode, Opcode::Two(_) | Opcode::Compare(..));
        let is_float = match own.opcode {
            Opcode::Two(two) => two.is_float(),
            opcode => matches!(opcode, Opcode::Compare(Compared::Float, _)),
        };
        for operand in &own.operands {
            match operand.from {
                From::Register(register) if operand.is_half => {
                    assert!(register.at() < HALVED_WORDS, "{own:?} has no such half");
                }
                From::Bits(bits) if is_two && is_float => {
                    assert!(float_number(bits, operand.is_half).is_some(), "{own:?}");
                }
                From::Bits(bits) if is_two => {
                    assert!(holds_whole(bits, operand.is_half), "{own:?}");
                }
                _ => {}
            }
        }
        let registers = own
            .operands
            .iter()
            .filter(|operand| operand.register().is_some());
        let needed = match own.opcode {
            Opcode::Two(_) | Opcode::Compare(..) => own.operands.len() - 1,
            Opcode::Three(_) => 1,
            Opcode::Move | Opcode::Convert { .. } => 0,
            _ => own.operands.len(),
        };
        assert!(registers.count() >= needed, "{own:?} takes registers");
    }

    fn word(&self, operand: Operand, lane: usize, at: usize) -> u32 {
        let word = match operand.from {
            From::Bits(bits) => bits,
            From::Word(word) => self.constants[usize::from(word) + at],
            From::Register(register) => {
                let at = usize::from(register.at()) + at;
                match register.file {
                    VECTOR => self.vectors[lane][at],
                    SHARED => self.shared[at],
                    other => panic!("no word in file {other}"),
                }
            }
        };
        if operand.is_half { word & 0xFFFF } else { word }
    }

    /// A whole number, its sign changed where the operand says so.
    fn whole(&self, operand: Operand, lane: usize) -> u32 {
        assert!(!operand.is_absolute, "{operand:?} of a whole number");
        let word = self.word(operand, lane, 0);
        let word = match operand.is_negated {
            true => word.wrapping_neg(),
            false => word,
        };
        if operand.is_half { word & 0xFFFF } else { word }
    }

    fn float(&self, operand: Operand, lane: usize) -> f64 {
        let word = self.word(operand, lane, 0);
        let mut number = match operand.is_half {
            true => half_to_double(word as u16),
            false => f64::from(f32::from_bits(word)),
        };
        if operand.is_absolute {
            number = number.abs();
        }
        if operand.is_negated { -number } else { number }
    }

    fn wide(&self, operand: Operand, lane: usize) -> u64 {
        let [low, high] = [0, 1].map(|at| u64::from(self.word(operand, lane, at)));
        high << 32 | low
    }

    /// Runs what gives results or changes memory for the lanes of `group`.
    fn compute(&mut self, own: &AdrenoInstruction, group: &[usize]) {
        Self::check(own);
        if self.touch_memory(own, group) || self.name(own, group) {
            return;
        }
        let given: Vec<u32> = group
            .iter()
            .map(|&lane| self.given(own, lane, group))
            .collect();
        for (&lane, word) in group.iter().zip(given) {
            let is_first = lane == group[0];
            self.take(own, lane, &[word], is_first);
        }
    }

    /// Runs what fills more than a word, or a register that has a name; whether it did.
    fn name(&mut self, own: &AdrenoInstruction, group: &[usize]) -> bool {
        match own.opcode {
            Opcode::Nothing(_) | Opcode::Fence(_) | Opcode::DropCached | Opcode::MeetWorkgroup => {}
            Opcode::SetIndex => {
                for &lane in group {
                    self.indexes[lane] = self.word(own.operands[0], lane, 0) as u16 as i16;
                }
            }
            Opcode::Swap => {
                let [a, b] = [0, 1].map(|place| own.operands[place].register().unwrap());
                for &lane in group {
                    let (a, b) = (usize::from(a.at()), usize::from(b.at()));
                    self.vectors[lane].swap(a, b);
                }
            }
            Opcode::RunningLanes => {
                let result = own.result.expect("a register for the lanes");
                assert_eq!(result.file, SHARED);
                for at in 0..usize::from(result.size) {
                    let bits = group.iter().filter(|&&lane| lane / 32 == at);
                    let word = bits.fold(0, |word, lane| word | 1u32 << (lane % 32));
                    self.shared[usize::from(result.at()) + at] = word;
                }
            }
            _ => return false,
        }
        true
    }

    /// Puts what an instruction gives in its register.
    fn take(&mut self, own: &AdrenoInstruction, lane: usize, words: &[u32], is_first: bool) {
        const HALF: u32 = 0xFFFF;
        let register = own.result.expect("a register for the result");
        assert_eq!(words.len(), usize::from(register.size), "{own:?}");
        let at = usize::from(register.at());
        for (at, &word) in (at..).zip(words) {
            match register.file {
                PREDICATE => self.truths[lane][at] = word != 0,
                SHARED if is_first => self.shared[at] = word,
                SHARED => {}
                _ if own.is_half_result => {
                    assert!(register.at() < HALVED_WORDS, "{own:?} has no such half");
                    let old = self.vectors[lane][at];
                    self.vectors[lane][at] = old & !HALF | word & HALF;
                }
                _ => self.vectors[lane][at] = word,
            }
        }
    }

    fn given(&self, own: &AdrenoInstruction, lane: usize, group: &[usize]) -> u32 {
        let whole = |place: usize| self.whole(own.operands[place], lane);
        match own.opcode {
            Opcode::Move => self.word(own.operands[0], lane, 0),
            Opcode::Convert { from, to, rounding } => {
                let operand = own.operands[0];
                assert_eq!(to.is_half(), own.is_half_result);
                converted(self.word(operand, lane, 0), from, to, rounding)
            }
            Opcode::ReadConstant => {
                let place = i32::from(self.indexes[lane]) + own.offset;
                self.constants[place as usize]
            }
            Opcode::Two(two) if two.is_float() => self.float_of_two(own, two, lane),
            Opcode::Two(two) => self.whole_of_two(own, two, lane),
            Opcode::Compare(compared, condition) => {
                let [a, b] = [own.operands[0], own.operands[1]];
                let signed = |operand: Operand| match operand.is_half {
                    true => i32::from(self.whole(operand, lane) as u16 as i16),
                    false => self.whole(operand, lane) as i32,
                };
                u32::from(match compared {
                    Compared::Float => holds(condition, &self.float(a, lane), &self.float(b, lane)),
                    Compared::Unsigned => holds(condition, &whole(0), &whole(1)),
                    Compared::Signed => holds(condition, &signed(a), &signed(b)),
                })
            }
            Opcode::Three(three) => match three {
                Three::MultiplyAdd | Three::HalfMultiplyAdd => {
                    let is_half = three == Three::HalfMultiplyAdd;
                    let [a, b, c] = [0, 1, 2].map(|place| self.float(own.operands[place], lane));
                    let product = float_word(a * b, is_half);
                    let product = match is_half {
                        true => half_to_double(product as u16),
                        false => f64::from(f32::from_bits(product)),
                    };
                    Self::clamped(own, product + c, is_half)
                }
                Three::AddUpperProduct => {
                    let product = (whole(0) >> 16).wrapping_mul(whole(1) & 0xFFFF);
                    (product << 16).wrapping_add(whole(2))
                }
                Three::Select => {
                    let place = if whole(1) != 0 { 0 } else { 2 };
                    whole(place)
                }
                Three::ShiftRightAnd => whole(1) >> (whole(0) & 31) & whole(2),
            },
            Opcode::Math(function) => {
                let number = self.float(own.operands[0], lane) as f32;
                function_of(function, number).to_bits()
            }
            Opcode::Shuffle(partner) => {
                let other = match partner {
                    Partner::Named => lane & !3 | self.word(own.operands[1], lane, 0) as usize & 3,
                    Partner::Across => lane ^ 1,
                    Partner::Down => lane ^ 2,
                    Partner::Diagonal => lane ^ 3,
                };
                assert!(group.contains(&other), "{own:?} without the whole quad");
                self.word(own.operands[0], other, 0)
            }
            Opcode::LaneNumber => {
                assert!(
                    self.generation > Generation::Adreno6,
                    "no lane has a number"
                );
                lane as u32
            }
            other => panic!("a compute shader has no {other:?}"),
        }
    }

    fn clamped(own: &AdrenoInstruction, number: f64, is_half: bool) -> u32 {
        let number = match own.is_clamped {
            true if number.is_nan() => 0.0,
            true => number.clamp(0.0, 1.0),
            false => number,
        };
        float_word(number, is_half)
    }

    fn float_of_two(&self, own: &AdrenoInstruction, two: Two, lane: usize) -> u32 {
        let is_half = own.operands[0].is_half;
        assert_eq!(is_half, own.is_half_result, "{own:?}");
        let numbers: Vec<f64> = own
            .operands
            .iter()
            .map(|&operand| self.float(operand, lane))
            .collect();
        let a = numbers[0];
        let b = numbers.get(1).copied().unwrap_or(0.0);
        let number = match two {
            Two::FAdd => a + b,
            Two::FMul => a * b,
            Two::FMin => extreme(a, b, true),
            Two::FMax => extreme(a, b, false),
            Two::FSign => a,
            Two::FFloor => a.floor(),
            Two::FCeil => a.ceil(),
            Two::FRoundEven => a.round_ties_even(),
            Two::FTruncate => a.trunc(),
            other => panic!("{other:?} is not of floats"),
        };
        Self::clamped(own, number, is_half)
    }

    fn whole_of_two(&self, own: &AdrenoInstruction, two: Two, lane: usize) -> u32 {
        const HALF: u32 = 0xFFFF;
        let words: Vec<u32> = own
            .operands
            .iter()
            .map(|&operand| self.whole(operand, lane))
            .collect();
        let a = words[0];
        let b = words.get(1).copied().unwrap_or(0);
        let signed = |word: u32| match own.operands[0].is_half {
            true => i32::from(word as u16 as i16),
            false => word as i32,
        };
        match two {
            Two::Add => a.wrapping_add(b),
            Two::Subtract => a.wrapping_sub(b),
            Two::UMin => a.min(b),
            Two::UMax => a.max(b),
            Two::SMin => signed(a).min(signed(b)) as u32,
            Two::SMax => signed(a).max(signed(b)) as u32,
            Two::Sign => a,
            Two::And => a & b,
            Two::Or => a | b,
            Two::Not => !a,
            Two::Xor => a ^ b,
            Two::MultiplyHalves => (a & HALF) * (b & HALF),
            Two::ReverseBits => a.reverse_bits(),
            Two::LeadingZeros if a == 0 => u32::MAX,
            Two::LeadingZeros => a.leading_zeros(),
            Two::ShiftLeft => a << (b & 31),
            Two::ShiftRight => a >> (b & 31),
            Two::ShiftRightSigned => (signed(a) >> (b & 31)) as u32,
            Two::CountBits => {
                assert!(own.operands[0].is_half, "only halves are counted");
                a.count_ones()
            }
            other => panic!("{other:?} is not of whole numbers"),
        }
    }

    /// The byte an access starts at.
    fn place(&self, own: &AdrenoInstruction, memory: Memory, lane: usize, kind: Type) -> usize {
        let address = own.operands[0];
        let bytes = bytes_of(kind);
        let place = match memory {
            Memory::Global => {
                let more = i64::from(own.offset) * bytes as i64;
                let place = self.wide(address, lane).wrapping_add_signed(more);
                assert_eq!((place >> 32) as u32, self.high, "{own:?} at {place:#x}");
                place as u32
            }
            _ => self.word(address, lane, 0).wrapping_add_signed(own.offset),
        };
        let place = place as usize;
        assert!(place.is_multiple_of(bytes), "{own:?} at {place:#x}");
        place
    }

    fn bytes_in(&mut self, memory: Memory, lane: usize) -> &mut [u8] {
        match memory {
            Memory::Global => self.memory,
            Memory::Shared => &mut self.shared_memory,
            Memory::Scratch => &mut self.scratch[lane],
        }
    }

    fn load(&mut self, memory: Memory, lane: usize, at: usize, bytes: usize) -> Vec<u32> {
        self.bytes_in(memory, lane)[at..at + bytes]
            .chunks(4)
            .map(|chunk| {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                u32::from_le_bytes(word)
            })
            .collect()
    }

    fn store(&mut self, memory: Memory, lane: usize, at: usize, bytes: usize, words: &[u32]) {
        let given: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.bytes_in(memory, lane)[at..at + bytes].copy_from_slice(&given[..bytes]);
    }

    fn data(&self, operand: Operand, lane: usize) -> Vec<u32> {
        let size = operand.register().map_or(1, |register| register.size);
        (0..usize::from(size))
            .map(|at| self.word(operand, lane, at))
            .collect()
    }

    /// Runs an instruction that loads or stores; whether it is one.
    fn touch_memory(&mut self, own: &AdrenoInstruction, group: &[usize]) -> bool {
        match own.opcode {
            Opcode::Load(memory, kind) => {
                assert_eq!(kind.is_half(), own.is_half_result, "{own:?}");
                let count = usize::from(own.result.map_or(1, |result| result.size));
                for &lane in group {
                    let at = self.place(own, memory, lane, kind);
                    let words = self.load(memory, lane, at, bytes_of(kind) * count);
                    self.take(own, lane, &words, true);
                }
            }
            Opcode::Store(memory, kind) => {
                assert_eq!(kind.is_half(), own.operands[1].is_half, "{own:?}");
                for &lane in group {
                    let at = self.place(own, memory, lane, kind);
                    let words = self.data(own.operands[1], lane);
                    self.store(memory, lane, at, bytes_of(kind) * words.len(), &words);
                }
            }
            Opcode::StoreConstant => {
                assert_eq!(group.len(), 1, "one lane writes constants");
                let words = self.data(own.operands[0], group[0]);
                let at = own.offset as usize;
                self.constants[at..at + words.len()].copy_from_slice(&words);
            }
            Opcode::Atomic(memory, atomic, kind) => {
                for &lane in group {
                    self.change(own, (memory, atomic, kind), lane);
                }
            }
            _ => return false,
        }
        true
    }

    fn change(
        &mut self,
        own: &AdrenoInstruction,
        (memory, atomic, kind): (Memory, Atomic, Type),
        lane: usize,
    ) {
        assert_eq!(own.offset, 0, "{own:?} has no room for an offset");
        let words = if kind == Type::U8 { 2 } else { 1 };
        let at = self.place(own, memory, lane, Type::U32);
        let number = |words: &[u32]| {
            let high = words.get(1).copied().unwrap_or(0);
            u64::from(high) << 32 | u64::from(words[0])
        };
        let old = self.load(memory, lane, at, words * 4);
        let given = self.data(own.operands[1], lane);
        let given: Vec<u64> = given.chunks(words).map(number).collect();
        let new = changed(atomic, kind, number(&old), &given);
        let new = [new as u32, (new >> 32) as u32];
        self.store(memory, lane, at, words * 4, &new);
        self.take(own, lane, &old, true);
    }
}
