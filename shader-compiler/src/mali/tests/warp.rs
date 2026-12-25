//! Runs a program's instructions for the lanes of one warp, which meet only where an instruction
//! says so, and watches that nothing is read before the waits say it is there and that no
//! instruction names more than the encoding has room for.

use super::super::LANES;
use super::super::encode::Form;
use super::super::instruction::{
    After, Atomic, Clamp, Condition, Data, From, Joined, Logic, MaliInstruction, Memory, Missing,
    Number, One, Opcode, Operand, Part, Partner, Purpose, Rounding, Shift, Special, Truth, Two,
    Wide, small_constant,
};
use crate::fold::{double_to_half, half_to_double};
use crate::machine::{Program, Register, Step};

const LANE_COUNT: usize = LANES as usize;
const UNITS: usize = 64;
const UNIFORM_WORDS: usize = 256;
const MOST_STEPS: usize = 4_000_000;
const NOTHING: u32 = 0xDEAD_BEEF;
const SCRATCH_HIGH: u32 = 0x5C5C_0000;
const SHARED_HIGH: u32 = 0x5A5A_0000;
const ALL_SLOTS: u8 = 7;

/// Lanes that run together.
#[derive(Debug, Clone)]
struct Band {
    lanes: Vec<usize>,
    block: usize,
    step: usize,
    /// Whether it waits for others to join.
    is_met: bool,
}

/// What is under way in one lane, by slots.
#[derive(Debug, Clone)]
struct UnderWay {
    units: [u8; UNITS],
    loads: [u8; 3],
    stores: [u8; 3],
}

pub(super) struct Warp<'a> {
    /// Global memory, whose addresses all have `high` above them.
    pub memory: &'a mut [u8],
    pub high: u32,
    form: Form,
    uniforms: Vec<u32>,
    scratch: Vec<Vec<u8>>,
    shared: Vec<u8>,
    /// By lane and register.
    registers: Vec<Vec<u32>>,
    under_way: Vec<UnderWay>,
}

fn holds<T: PartialOrd>(condition: Condition, a: &T, b: &T) -> bool {
    match condition {
        Condition::Equal => a == b,
        Condition::Greater => a > b,
        Condition::NotEqual => a != b,
        Condition::Less => a < b,
        Condition::LessEqual => a <= b,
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

fn clamped(number: f64, clamp: Clamp) -> f64 {
    let (least, most) = match clamp {
        Clamp::None => return number,
        Clamp::BetweenMinusOneAndOne => (-1.0, 1.0),
        Clamp::BetweenZeroAndOne => (0.0, 1.0),
    };
    match number.is_nan() {
        true => 0.0,
        false => number.clamp(least, most),
    }
}

fn rounded(number: f64, rounding: Rounding) -> f64 {
    match rounding {
        Rounding::Nearest => number.round_ties_even(),
        Rounding::Up => number.ceil(),
        Rounding::Down => number.floor(),
        Rounding::ToZero => number.trunc(),
    }
}

/// `x` as a number near one and how many twos, or fours for a root, it is multiplied by.
fn taken_apart(x: f64, purpose: Purpose) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let exponent = x.abs().log2().floor() as i32;
    match purpose {
        Purpose::Root => {
            let fours = exponent.div_euclid(2);
            (x / 4f64.powi(fours), fours)
        }
        Purpose::Logarithm => {
            let part = x / 2f64.powi(exponent);
            match part >= 1.5 {
                true => (part / 2.0, exponent + 1),
                false => (part, exponent),
            }
        }
    }
}

fn changed(atomic: Atomic, is_wide: bool, old: u64, given: u64) -> u64 {
    let signed = |number: u64| match is_wide {
        true => number as i64,
        false => i64::from(number as u32 as i32),
    };
    match atomic {
        Atomic::Add => old.wrapping_add(given),
        Atomic::Exchange => given,
        Atomic::Least => old.min(given),
        Atomic::Most => old.max(given),
        Atomic::LeastSigned if signed(old) < signed(given) => old,
        Atomic::MostSigned if signed(old) > signed(given) => old,
        Atomic::LeastSigned | Atomic::MostSigned => given,
        Atomic::And => old & given,
        Atomic::Or => old | given,
        Atomic::Xor => old ^ given,
    }
}

const fn missing_word(missing: Missing) -> u32 {
    match missing {
        Missing::Zero => 0,
        Missing::AllOnes => u32::MAX,
        Missing::One => 1,
        Missing::LeastSigned => 1 << 31,
        Missing::MostSigned => u32::MAX >> 1,
        Missing::FloatOne => 1f32.to_bits(),
        Missing::MinusInfinity => f32::NEG_INFINITY.to_bits(),
        Missing::Infinity => f32::INFINITY.to_bits(),
    }
}

const fn kind_of(memory: Memory) -> usize {
    match memory {
        Memory::Shared => 1,
        Memory::Scratch => 2,
        _ => 0,
    }
}

fn units_of(register: Register) -> std::ops::Range<usize> {
    let first = usize::from(register.at());
    first..first + usize::from(register.size)
}

impl<'a> Warp<'a> {
    pub(super) fn new(
        (memory, high): (&'a mut [u8], u32),
        form: Form,
        mut uniforms: Vec<u32>,
        scratch_bytes: u32,
        shared_bytes: u32,
    ) -> Self {
        uniforms.resize(UNIFORM_WORDS, NOTHING);
        let idle = UnderWay {
            units: [0; UNITS],
            loads: [0; 3],
            stores: [0; 3],
        };
        Self {
            memory,
            high,
            form,
            uniforms,
            scratch: vec![vec![0; scratch_bytes as usize]; LANE_COUNT],
            shared: vec![0; shared_bytes as usize],
            registers: vec![vec![NOTHING; usize::from(form.units)]; LANE_COUNT],
            under_way: vec![idle; LANE_COUNT],
        }
    }

    /// Puts `word` of each lane in the register so many after r48, as the hardware does.
    pub(super) fn fill(&mut self, after: usize, word: impl Fn(usize) -> u32) {
        const UPPER: usize = 16;
        for (lane, registers) in self.registers.iter_mut().enumerate() {
            let at = registers.len() - UPPER + after;
            registers[at] = word(lane);
        }
    }

    /// Runs the program until every lane has ended.
    pub(super) fn run(&mut self, program: &Program<MaliInstruction>) {
        let mut bands = vec![Band {
            lanes: (0..LANE_COUNT).collect(),
            block: 0,
            step: 0,
            is_met: false,
        }];
        for _ in 0..MOST_STEPS {
            for band in &mut bands {
                while band.step == program.blocks[band.block].steps.len() {
                    (band.block, band.step) = (band.block + 1, 0);
                }
            }
            bands.sort_by_key(|band| (band.block, band.step, !band.is_met));
            let Some(first) = bands.first().cloned() else {
                return;
            };
            let joins = |band: &Band| {
                let is_there = (band.block, band.step) == (first.block, first.step);
                is_there && (first.is_met && band.is_met)
            };
            let mut together = first.clone();
            if first.is_met {
                let joined = bands.iter().filter(|band| joins(band));
                together.lanes = joined.flat_map(|band| band.lanes.clone()).collect();
                together.lanes.sort_unstable();
                bands.retain(|band| !joins(band));
            } else {
                bands.remove(0);
            }
            bands.extend(self.step(program, together));
        }
        panic!("the program does not end");
    }

    /// Runs one instruction and gives the bands its lanes go on in.
    fn step(&mut self, program: &Program<MaliInstruction>, band: Band) -> Vec<Band> {
        let Step::Own(own) = &program.blocks[band.block].steps[band.step] else {
            panic!("moves are left");
        };
        let group = &band.lanes[..];
        self.watch(own, group);
        let next = Band {
            step: band.step + 1,
            is_met: own.after == After::Meet,
            ..band.clone()
        };
        let mut bands = Vec::new();
        if own.opcode.is_jump() {
            let goal = own.goal.expect("a jump goes somewhere") as usize;
            let (going, staying): (Vec<usize>, Vec<usize>) =
                group.iter().partition(|&&lane| match own.opcode {
                    Opcode::JumpWhere { is_inverted } => {
                        (self.word(own.operands[0], lane, 0) == 0) == is_inverted
                    }
                    _ => true,
                });
            for (lanes, block, step) in [(going, goal, 0), (staying, band.block, band.step + 1)] {
                if !lanes.is_empty() {
                    bands.push(Band {
                        lanes,
                        block,
                        step,
                        is_met: next.is_met,
                    });
                }
            }
        } else {
            self.compute(own, group);
            bands.push(next);
        }
        self.wait(own, group);
        match own.after {
            After::End => Vec::new(),
            _ => bands,
        }
    }

    fn wait(&mut self, own: &MaliInstruction, group: &[usize]) {
        let slots = match own.after {
            After::Wait(slots) => slots,
            After::WaitForTests | After::WaitForAll => ALL_SLOTS,
            _ => return,
        };
        assert!(slots != 0, "{own:?} waits for nothing");
        for &lane in group {
            let under_way = &mut self.under_way[lane];
            let units = under_way.units.iter_mut();
            let memory = under_way.loads.iter_mut().chain(&mut under_way.stores);
            for mask in units.chain(memory) {
                *mask &= !slots;
            }
        }
    }

    /// Fails where an instruction reads or writes what is still under way, and notes what it
    /// starts itself.
    fn watch(&mut self, own: &MaliInstruction, group: &[usize]) {
        let given = own.operands.iter().filter_map(|operand| operand.register());
        let named: Vec<Register> = given.chain(own.handed).chain(own.result).collect();
        let touched = match own.opcode {
            Opcode::Load(memory, _) => Some((kind_of(memory), false)),
            Opcode::Store(memory, _) | Opcode::Atomic { memory, .. } => {
                Some((kind_of(memory), true))
            }
            _ => None,
        };
        for &lane in group {
            let under_way = &mut self.under_way[lane];
            for unit in named.iter().flat_map(|&register| units_of(register)) {
                assert_eq!(under_way.units[unit], 0, "{own:?} names unit {unit}");
            }
            if let Some((kind, changes)) = touched {
                assert_eq!(under_way.stores[kind], 0, "{own:?} comes too early");
                assert!(!changes || under_way.loads[kind] == 0, "{own:?} too");
            }
            if !own.opcode.is_message() {
                continue;
            }
            let slot = 1u8.checked_shl(own.slot.into()).unwrap_or(0);
            for unit in own.result.into_iter().flat_map(units_of) {
                under_way.units[unit] = slot;
            }
            match touched {
                Some((kind, true)) => under_way.stores[kind] |= slot,
                Some((kind, false)) => under_way.loads[kind] |= slot,
                None => {}
            }
        }
    }

    /// Fails where an instruction names more than its encoding has room for, or several words
    /// that don't lie as the hardware takes them.
    fn check(&self, own: &MaliInstruction) {
        let has_free_zero = self.form.generation.has_free_zero();
        let mut words = Vec::new();
        let mut pairs = Vec::new();
        let mut specials = Vec::new();
        for operand in &own.operands {
            match operand.from {
                From::Register(_) => {}
                From::Bits(0) if has_free_zero => {}
                From::Bits(bits) => {
                    assert!(small_constant(bits).is_some(), "{own:?} names {bits:#x}");
                    words.push(operand.from);
                }
                From::Word(place) => {
                    words.push(operand.from);
                    pairs.push(place / 2);
                }
                From::Pair(place) => {
                    assert!(place.is_multiple_of(2), "{own:?}");
                    words.extend([From::Word(place), From::Word(place + 1)]);
                    pairs.push(place / 2);
                }
                From::Special(special) => {
                    words.push(operand.from);
                    specials.push(special);
                    let is_message = own.opcode.is_message();
                    assert!(!(is_message && special == Special::Lane), "{own:?}");
                }
            }
        }
        words.dedup();
        pairs.dedup();
        let is_wide = specials.iter().any(|special| special.is_wide());
        assert!(words.len() + usize::from(is_wide) <= 2, "{own:?}");
        assert!(pairs.len() + specials.len() <= 1, "{own:?}");
        let given = own.operands.iter().filter_map(|operand| operand.register());
        for register in given.chain(own.handed).chain(own.result) {
            let first = self.form.number(register.at());
            assert!(register.size == 1 || first.is_multiple_of(2), "{own:?}");
            for at in 1..register.size {
                let number = self.form.number(register.at() + u16::from(at));
                assert_eq!(number, first + at, "{own:?} has registers apart");
            }
        }
        for operand in &own.operands {
            let is_even = match operand.from {
                From::Register(register) => register.at().is_multiple_of(2),
                From::Word(place) => place.is_multiple_of(2),
                _ => false,
            };
            assert!(operand.part != Part::Widened || is_even, "{own:?}");
        }
    }

    /// The word `at` of an operand, whichever part of it is asked for.
    fn word(&self, operand: Operand, lane: usize, at: usize) -> u32 {
        match operand.from {
            From::Bits(bits) => bits,
            From::Word(place) => self.uniforms[usize::from(place)],
            From::Pair(place) => self.uniforms[usize::from(place) + at],
            From::Register(register) => self.registers[lane][usize::from(register.at()) + at],
            From::Special(Special::Scratch) => [0, SCRATCH_HIGH][at],
            From::Special(Special::Shared) => [0, SHARED_HIGH][at],
            From::Special(Special::Lane) => lane as u32,
            From::Special(other) => panic!("a compute shader has no {other:?}"),
        }
    }

    /// The part of a word that is asked for, as a whole number.
    fn whole(&self, operand: Operand, lane: usize, is_signed: bool) -> u32 {
        let word = self.word(operand, lane, 0);
        let half = |half: u16| match is_signed {
            true => i32::from(half as i16) as u32,
            false => half.into(),
        };
        match operand.part {
            Part::Whole | Part::Widened => word,
            Part::Low => half(word as u16),
            Part::High => half((word >> 16) as u16),
            Part::Byte(byte) => {
                let byte = (word >> (8 * u32::from(byte))) as u8;
                match is_signed {
                    true => i32::from(byte as i8) as u32,
                    false => byte.into(),
                }
            }
        }
    }

    fn wide(&self, operand: Operand, lane: usize, is_signed: bool) -> u64 {
        let low = self.word(operand, lane, 0);
        if operand.part == Part::Widened {
            return match is_signed {
                true => i64::from(low as i32) as u64,
                false => low.into(),
            };
        }
        let is_whole = match operand.from {
            From::Register(register) => register.size == 2,
            from => matches!(from, From::Pair(_) | From::Special(_)),
        };
        assert!(is_whole, "{operand:?} is not 64 bits");
        u64::from(self.word(operand, lane, 1)) << 32 | u64::from(low)
    }

    /// A float, out of a half where the operand names one.
    fn float(&self, operand: Operand, lane: usize) -> f64 {
        let word = self.word(operand, lane, 0);
        let mut number = match operand.part {
            Part::Low => half_to_double(word as u16),
            Part::High => half_to_double((word >> 16) as u16),
            _ => f64::from(f32::from_bits(word)),
        };
        if operand.is_absolute {
            number = number.abs();
        }
        if operand.is_negated { -number } else { number }
    }

    /// Runs what gives results or changes memory for the lanes of `group`.
    fn compute(&mut self, own: &MaliInstruction, group: &[usize]) {
        self.check(own);
        match own.opcode {
            Opcode::Nothing => return,
            Opcode::Load(_, data) => {
                for &lane in group {
                    let words = own.result.map_or(1, |result| result.size.into());
                    let bytes = match data {
                        Data::Byte => 1,
                        Data::Half => 2,
                        Data::Words => words * 4,
                    };
                    let loaded = self.load(own, lane, bytes);
                    self.take(own, lane, &loaded);
                }
                return;
            }
            Opcode::Store(_, data) => {
                for &lane in group {
                    let words = self.handed(own, lane);
                    let bytes = match data {
                        Data::Byte => 1,
                        Data::Half => 2,
                        Data::Words => words.len() * 4,
                    };
                    self.store(own, lane, bytes, &words);
                }
                return;
            }
            Opcode::Atomic {
                atomic,
                is_compared,
                ..
            } => {
                for &lane in group {
                    self.change(own, (atomic, is_compared), lane);
                }
                return;
            }
            _ => {}
        }
        let given: Vec<Vec<u32>> = group
            .iter()
            .map(|&lane| self.given(own, lane, group))
            .collect();
        for (&lane, words) in group.iter().zip(given) {
            self.take(own, lane, &words);
        }
    }

    fn take(&mut self, own: &MaliInstruction, lane: usize, words: &[u32]) {
        const HALF: u32 = 0xFFFF;
        let register = own.result.expect("a register for the result");
        assert_eq!(words.len(), usize::from(register.size), "{own:?}");
        for (at, &word) in units_of(register).zip(words) {
            let old = self.registers[lane][at];
            self.registers[lane][at] = match own.is_half_result {
                true => old & !HALF | word & HALF,
                false => word,
            };
        }
    }

    fn given(&self, own: &MaliInstruction, lane: usize, group: &[usize]) -> Vec<u32> {
        let operand = |place: usize| own.operands[place];
        let whole = |place: usize| self.whole(operand(place), lane, false);
        let float = |place: usize| self.float(operand(place), lane);
        let of_float = |number: f64| {
            let number = clamped(number, own.clamp);
            match own.is_half_result {
                true => double_to_half(number).into(),
                false => (number as f32).to_bits(),
            }
        };
        vec![match own.opcode {
            Opcode::Move => self.word(operand(0), lane, 0),
            Opcode::AddImmediate => whole(0).wrapping_add(own.immediate),
            Opcode::One(one) => self.of_one(one, operand(0), lane),
            Opcode::Two(two, number) => match number {
                Number::Float => of_float(Self::of_floats(two, float(0), float(1))),
                Number::Halves => {
                    let number = clamped(Self::of_floats(two, float(0), float(1)), own.clamp);
                    u32::from(double_to_half(number)) * 0x1_0001
                }
                _ => {
                    let [a, b] = [0, 1]
                        .map(|place| self.whole(operand(place), lane, number == Number::Signed));
                    match two {
                        Two::Add => a.wrapping_add(b),
                        Two::Subtract => a.wrapping_sub(b),
                        Two::Multiply => a.wrapping_mul(b),
                        Two::JoinHalves => a & 0xFFFF | b << 16,
                        other => panic!("{other:?} is not of whole numbers"),
                    }
                }
            },
            Opcode::Wide { wide, is_signed } => {
                let [a, b] = [0, 1].map(|place| self.wide(operand(place), lane, is_signed));
                let result = match wide {
                    Wide::Add => a.wrapping_add(b),
                    Wide::Subtract => a.wrapping_sub(b),
                    Wide::Multiply => {
                        let are_words = [0, 1].map(|place| operand(place).part == Part::Widened);
                        assert_eq!(are_words, [true; 2], "{own:?}");
                        a.wrapping_mul(b)
                    }
                };
                return vec![result as u32, (result >> 32) as u32];
            }
            Opcode::MultiplyAdd(Number::Halves) => {
                let number = clamped(float(0) * float(1) + float(2), own.clamp);
                u32::from(double_to_half(number)) * 0x1_0001
            }
            Opcode::MultiplyAdd(_) => {
                let [a, b, c] = [0, 1, 2].map(|place| float(place) as f32);
                of_float(a.mul_add(b, c).into())
            }
            Opcode::MultiplyAddScaled { is_root } => {
                let (a, b) = (float(0), float(1));
                let scale = 2f64.powi(whole(3) as i32);
                match is_root && (a == 0.0 || a.is_infinite()) {
                    true => of_float(a),
                    false => of_float((a * b + float(2)) * scale),
                }
            }
            Opcode::Logic {
                logic,
                shift,
                is_wide,
                turns_last,
                turns_result,
            } => {
                assert!(matches!(operand(1).part, Part::Byte(_)), "{own:?}");
                let by = whole(1);
                let is_right = |other: u64| if turns_last { !other } else { other };
                let joined = |a: u64, b: u64| match logic {
                    Logic::And => a & b,
                    Logic::Or => a | b,
                    Logic::Xor => a ^ b,
                };
                let result = match is_wide {
                    true => {
                        let [a, b] = [0, 2].map(|place| self.wide(operand(place), lane, false));
                        let moved = match shift {
                            Shift::Left => a << (by & 63),
                            Shift::Right => a >> (by & 63),
                            Shift::RightSigned => (a as i64 >> (by & 63)) as u64,
                        };
                        joined(moved, is_right(b))
                    }
                    false => {
                        let a = whole(0);
                        let moved = match shift {
                            Shift::Left => a << (by & 31),
                            Shift::Right => a >> (by & 31),
                            Shift::RightSigned => (a as i32 >> (by & 31)) as u32,
                        };
                        joined(moved.into(), is_right(whole(2).into()))
                    }
                };
                let result = if turns_result { !result } else { result };
                if is_wide {
                    return vec![result as u32, (result >> 32) as u32];
                }
                result as u32
            }
            Opcode::Compare {
                number,
                condition,
                gives,
                joined,
            } => self.compared(own, (number, condition), (gives, joined), lane),
            Opcode::Choose(number, condition) => {
                assert!(own.operands.iter().all(|one| one.is_plain()), "{own:?}");
                let is_so = self.is_so(own, (number, condition), lane).0;
                whole(if is_so { 2 } else { 3 })
            }
            Opcode::ChooseBits => whole(0) & whole(2) | whole(1) & !whole(2),
            Opcode::Ballot => {
                let voters = group
                    .iter()
                    .filter(|&&lane| self.word(operand(0), lane, 0) != 0);
                voters.fold(0, |ballot, lane| ballot | 1 << lane)
            }
            Opcode::Shuffle {
                partner,
                missing,
                order,
            } => {
                let within = (1usize << order) - 1;
                assert!(matches!(operand(1).part, Part::Byte(_)), "{own:?}");
                let number = whole(1) as usize;
                let numbers = group.iter().map(|&one| self.whole(operand(1), one, false));
                let is_same = numbers.into_iter().all(|one| one as usize == number);
                assert!(is_same, "{own:?} names different lanes");
                let other = match partner {
                    Partner::Named => lane & !within | number & within,
                    Partner::Apart => lane ^ number & within,
                };
                match group.contains(&other) {
                    true => self.word(operand(0), other, 0),
                    false => missing_word(missing),
                }
            }
            other => panic!("a compute shader has no {other:?}"),
        }]
    }

    fn of_one(&self, one: One, operand: Operand, lane: usize) -> u32 {
        let word = self.word(operand, lane, 0);
        let float = || {
            assert_eq!(operand.part, Part::Whole, "{operand:?} of {one:?}");
            self.float(operand, lane)
        };
        let of = |number: f64| (number as f32).to_bits();
        let angle = f64::from(word & 63) * std::f64::consts::PI / 32.0;
        match one {
            One::LeadingZeros => word.leading_zeros(),
            One::CountBits => word.count_ones(),
            One::ReverseBits => word.reverse_bits(),
            One::Widen { is_signed } => self.whole(operand, lane, is_signed),
            One::FromSigned => of(f64::from(word as i32)),
            One::FromUnsigned => of(f64::from(word)),
            One::ToSigned(rounding) => rounded(float(), rounding) as i32 as u32,
            One::ToUnsigned(rounding) => rounded(float(), rounding) as u32,
            One::Round(rounding) => of(rounded(float(), rounding)),
            One::Fraction(purpose) => of(taken_apart(float(), purpose).0),
            One::Exponent(purpose) => taken_apart(float(), purpose).1 as u32,
            One::Reciprocal => of(float().recip()),
            One::InverseRoot => of(float().sqrt().recip()),
            One::SineEntry => of(angle.sin()),
            One::CosineEntry => of(angle.cos()),
            One::LogarithmEntry => {
                let part = taken_apart(float(), Purpose::Logarithm).0;
                of(match part == 1.0 {
                    true => std::f64::consts::LOG2_E,
                    false => part.log2() / (part - 1.0),
                })
            }
        }
    }

    fn of_floats(two: Two, a: f64, b: f64) -> f64 {
        match two {
            Two::Add => a + b,
            Two::Least => extreme(a, b, true),
            Two::Most => extreme(a, b, false),
            Two::AddScaled => a + taken_apart(b, Purpose::Logarithm).0,
            Two::Exponential => {
                let fixed = (a as f32).to_bits() as i32;
                (f64::from(fixed) / f64::from(1 << 24)).exp2()
            }
            other => panic!("{other:?} is not of floats"),
        }
    }

    /// Whether a comparison holds, and whether its numbers are the same.
    fn is_so(
        &self,
        own: &MaliInstruction,
        (number, condition): (Number, Condition),
        lane: usize,
    ) -> (bool, bool) {
        let [a, b] = [own.operands[0], own.operands[1]];
        match number {
            Number::Float => {
                let [a, b] = [a, b].map(|operand| self.float(operand, lane));
                (holds(condition, &a, &b), a == b)
            }
            Number::Signed => {
                let [a, b] = [a, b].map(|operand| self.whole(operand, lane, true) as i32);
                (holds(condition, &a, &b), a == b)
            }
            _ => {
                let [a, b] = [a, b].map(|operand| self.whole(operand, lane, false));
                (holds(condition, &a, &b), a == b)
            }
        }
    }

    fn compared(
        &self,
        own: &MaliInstruction,
        asked: (Number, Condition),
        (gives, joined): (Truth, Joined),
        lane: usize,
    ) -> u32 {
        let before = self.word(own.operands[2], lane, 0) != 0;
        let (is_so, is_same) = self.is_so(own, asked, lane);
        let is_so = match joined {
            Joined::Or => is_so || before,
            Joined::And => is_so && before,
            Joined::Below => is_so || is_same && before,
        };
        match (is_so, gives) {
            (false, _) => 0,
            (true, Truth::AllOnes) => u32::MAX,
            (true, Truth::One | Truth::Carried) => 1,
        }
    }

    fn handed(&self, own: &MaliInstruction, lane: usize) -> Vec<u32> {
        let handed = own.handed.expect("registers handed over");
        self.registers[lane][units_of(handed)].to_vec()
    }

    /// The memory an access is to and the byte it starts at.
    fn place(&mut self, own: &MaliInstruction, lane: usize, bytes: usize) -> (&mut [u8], usize) {
        let address = self.wide(own.operands[0], lane, false);
        let place = address.wrapping_add_signed(own.offset.into());
        let at = place as u32 as usize;
        assert!(at.is_multiple_of(bytes.min(4)), "{own:?} at {place:#x}");
        let memory = match (place >> 32) as u32 {
            SCRATCH_HIGH => &mut self.scratch[lane][..],
            SHARED_HIGH => &mut self.shared[..],
            high if high == self.high => &mut *self.memory,
            _ => panic!("{own:?} at {place:#x}"),
        };
        (memory, at)
    }

    fn load(&mut self, own: &MaliInstruction, lane: usize, bytes: usize) -> Vec<u32> {
        let (memory, at) = self.place(own, lane, bytes);
        memory[at..at + bytes]
            .chunks(4)
            .map(|chunk| {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                u32::from_le_bytes(word)
            })
            .collect()
    }

    fn store(&mut self, own: &MaliInstruction, lane: usize, bytes: usize, words: &[u32]) {
        let given: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let (memory, at) = self.place(own, lane, bytes);
        memory[at..at + bytes].copy_from_slice(&given[..bytes]);
    }

    fn change(
        &mut self,
        own: &MaliInstruction,
        (atomic, is_compared): (Atomic, bool),
        lane: usize,
    ) {
        assert_eq!(own.offset, 0, "{own:?} has no room for an offset");
        let words = own.result.map_or(1, |result| usize::from(result.size));
        let number = |words: &[u32]| {
            let high = words.get(1).copied().unwrap_or(0);
            u64::from(high) << 32 | u64::from(words[0])
        };
        let old = self.load(own, lane, words * 4);
        let handed = self.handed(own, lane);
        let given: Vec<u64> = handed.chunks(words).map(number).collect();
        let is_made = !is_compared || number(&old) == given[1];
        if is_made {
            let new = changed(atomic, words == 2, number(&old), given[0]);
            let new = [new as u32, (new >> 32) as u32];
            self.store(own, lane, words * 4, &new);
        }
        self.take(own, lane, &old);
    }
}
