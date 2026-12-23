//! Integers of 8, 16 and 64 bits with those of 32, and what 32-bit ones lack: division, the
//! upper half of a product, bit fields and searches.

use super::Lowerer;
use crate::builder::Builder;
use crate::ir::{Alu, Value, Width};

/// Just below 2^32 as a float: a reciprocal scaled by it never passes the largest integer.
const SCALE_BELOW_ALL: u64 = 0x4f7f_fffe;

fn is_signed(alu: Alu) -> bool {
    matches!(
        alu,
        Alu::SDiv
            | Alu::SRem
            | Alu::SMulHigh
            | Alu::ShiftRightSigned
            | Alu::SMin
            | Alu::SMax
            | Alu::SLess
            | Alu::FindHighestSigned
            | Alu::ExtractSigned
    )
}

impl Lowerer<'_> {
    pub(super) fn integer(
        &self,
        builder: &mut Builder,
        alu: Alu,
        arguments: &[Value],
        to: Width,
    ) -> Value {
        let width = match alu {
            Alu::Select => builder.width(arguments[1]),
            _ => builder.width(arguments[0]),
        };
        match width {
            Width::W64 => self.wide(builder, alu, arguments),
            Width::W8 | Width::W16 => self.narrow(builder, alu, arguments, width, to),
            Width::W32 | Width::Bool => self.whole(builder, alu, arguments, to),
        }
    }

    /// `alu` of integers of `width`, fewer than 32 bits, computed with 32.
    fn narrow(
        &self,
        builder: &mut Builder,
        alu: Alu,
        arguments: &[Value],
        width: Width,
        to: Width,
    ) -> Value {
        let fill = match is_signed(alu) {
            true => Alu::SToS,
            false => Alu::UToU,
        };
        let bits = width.bits();
        let widen =
            |builder: &mut Builder, value: Value| self.alu_to(builder, fill, &[value], Width::W32);
        let whole = match alu {
            Alu::Select => {
                let yes = widen(builder, arguments[1]);
                let no = widen(builder, arguments[2]);
                self.select(builder, arguments[0], yes, no)
            }
            Alu::ShiftLeft | Alu::ShiftRight | Alu::ShiftRightSigned => {
                let amount = self.shift_amount(builder, arguments[1], bits);
                let value = widen(builder, arguments[0]);
                self.alu(builder, alu, &[value, amount])
            }
            Alu::ExtractUnsigned | Alu::ExtractSigned => {
                let (at, count) = self.field_within(builder, arguments[1], arguments[2], bits);
                let value = widen(builder, arguments[0]);
                self.alu(builder, alu, &[value, at, count])
            }
            Alu::UMulHigh | Alu::SMulHigh => {
                let [a, b] = [arguments[0], arguments[1]].map(|value| widen(builder, value));
                let product = self.alu(builder, Alu::IMul, &[a, b]);
                self.with(builder, Alu::ShiftRight, product, u64::from(bits))
            }
            Alu::BitReverse => {
                let value = widen(builder, arguments[0]);
                let reversed = self.alu(builder, alu, &[value]);
                self.with(builder, Alu::ShiftRight, reversed, u64::from(32 - bits))
            }
            _ if arguments.len() == 1 => {
                let value = widen(builder, arguments[0]);
                self.alu(builder, alu, &[value])
            }
            _ => {
                let [a, b] = [arguments[0], arguments[1]].map(|value| widen(builder, value));
                self.alu(builder, alu, &[a, b])
            }
        };
        match builder.width(whole) == to {
            true => whole,
            false => self.alu_to(builder, Alu::UToU, &[whole], to),
        }
    }

    /// A shift's amount below `bits`, as 32 bits.
    pub(super) fn shift_amount(&self, builder: &mut Builder, amount: Value, bits: u32) -> Value {
        let amount = match builder.width(amount) {
            Width::W32 => amount,
            _ => self.alu_to(builder, Alu::UToU, &[amount], Width::W32),
        };
        match builder.known(amount) {
            Some(known) if known < u64::from(bits) => amount,
            _ => self.with(builder, Alu::And, amount, u64::from(bits - 1)),
        }
    }

    /// A bit field's start and length kept inside a value of `bits` bits.
    pub(super) fn field_within(
        &self,
        builder: &mut Builder,
        at: Value,
        count: Value,
        bits: u32,
    ) -> (Value, Value) {
        let [at, count] = [at, count].map(|value| match builder.width(value) {
            Width::W32 => value,
            _ => self.alu_to(builder, Alu::UToU, &[value], Width::W32),
        });
        if let (Some(first), Some(length)) = (builder.known(at), builder.known(count))
            && first < u64::from(bits)
            && first + length <= u64::from(bits)
        {
            return (at, count);
        }
        let at = self.with(builder, Alu::UMin, at, u64::from(bits - 1));
        let all = builder.integer(bits);
        let rest = self.alu(builder, Alu::ISub, &[all, at]);
        (at, self.alu(builder, Alu::UMin, &[count, rest]))
    }

    pub(super) fn halves(builder: &mut Builder, value: Value) -> [Value; 2] {
        [Alu::Low, Alu::High].map(|alu| builder.alu(alu, &[value]))
    }

    pub(super) fn join(builder: &mut Builder, low: Value, high: Value) -> Value {
        builder.alu(Alu::Join, &[low, high])
    }

    /// The 32-bit `value` as the lower half of 64 bits.
    fn wide_from(builder: &mut Builder, value: Value) -> Value {
        let zero = builder.integer(0);
        Self::join(builder, value, zero)
    }

    /// A truth value as 0 or 1 in 32 bits.
    pub(super) fn counted(&self, builder: &mut Builder, truth: Value) -> Value {
        let [one, zero] = [1, 0].map(|number| builder.integer(number));
        self.select(builder, truth, one, zero)
    }

    /// Both halves of the product of two 32-bit integers.
    fn full_product(&self, builder: &mut Builder, a: Value, b: Value) -> [Value; 2] {
        [Alu::IMul, Alu::UMulHigh].map(|alu| self.alu(builder, alu, &[a, b]))
    }

    fn wide(&self, builder: &mut Builder, alu: Alu, arguments: &[Value]) -> Value {
        let first = match alu {
            Alu::Select => arguments[1],
            _ => arguments[0],
        };
        let a = Self::halves(builder, first);
        match alu {
            Alu::Select => {
                let b = Self::halves(builder, arguments[2]);
                let [low, high] =
                    [0, 1].map(|half| self.select(builder, arguments[0], a[half], b[half]));
                return Self::join(builder, low, high);
            }
            Alu::Not => {
                let [low, high] = a.map(|half| self.alu(builder, Alu::Not, &[half]));
                return Self::join(builder, low, high);
            }
            Alu::INeg => {
                let zero = builder.constant(0, Width::W64);
                return self.alu(builder, Alu::ISub, &[zero, first]);
            }
            Alu::BitCount => {
                let [low, high] = a.map(|half| self.alu(builder, alu, &[half]));
                return self.alu(builder, Alu::IAdd, &[low, high]);
            }
            Alu::BitReverse => {
                let [low, high] = a.map(|half| self.alu(builder, alu, &[half]));
                return Self::join(builder, high, low);
            }
            Alu::FindLowest => return self.found_in_halves(builder, alu, [a[0], a[1]], [0, 32]),
            Alu::FindHighest => return self.found_in_halves(builder, alu, [a[1], a[0]], [32, 0]),
            Alu::FindHighestSigned => {
                let sign = self.with(builder, Alu::ShiftRightSigned, a[1], 31);
                let [low, high] = a.map(|half| self.alu(builder, Alu::Xor, &[half, sign]));
                let highest = Alu::FindHighest;
                return self.found_in_halves(builder, highest, [high, low], [32, 0]);
            }
            Alu::ShiftLeft | Alu::ShiftRight | Alu::ShiftRightSigned => {
                return self.wide_shift(builder, alu, a, arguments[1]);
            }
            Alu::ExtractUnsigned | Alu::ExtractSigned => {
                return self.extract(builder, alu, arguments);
            }
            Alu::UDiv | Alu::URem | Alu::SDiv | Alu::SRem => {
                return self.divide(builder, alu, arguments[0], arguments[1]);
            }
            _ => {}
        }
        let b = Self::halves(builder, arguments[1]);
        match alu {
            Alu::And | Alu::Or | Alu::Xor => {
                let [low, high] = [0, 1].map(|half| self.alu(builder, alu, &[a[half], b[half]]));
                Self::join(builder, low, high)
            }
            Alu::IAdd => {
                let low = self.alu(builder, Alu::IAdd, &[a[0], b[0]]);
                let is_past = self.alu(builder, Alu::ULess, &[low, a[0]]);
                let carry = self.counted(builder, is_past);
                let high = self.alu(builder, Alu::IAdd, &[a[1], b[1]]);
                let high = self.alu(builder, Alu::IAdd, &[high, carry]);
                Self::join(builder, low, high)
            }
            Alu::ISub => {
                let low = self.alu(builder, Alu::ISub, &[a[0], b[0]]);
                let is_below = self.alu(builder, Alu::ULess, &[a[0], b[0]]);
                let borrow = self.counted(builder, is_below);
                let high = self.alu(builder, Alu::ISub, &[a[1], b[1]]);
                let high = self.alu(builder, Alu::ISub, &[high, borrow]);
                Self::join(builder, low, high)
            }
            Alu::IMul => {
                let [low, high] = self.full_product(builder, a[0], b[0]);
                let across = self.alu(builder, Alu::IMul, &[a[0], b[1]]);
                let down = self.alu(builder, Alu::IMul, &[a[1], b[0]]);
                let high = self.alu(builder, Alu::IAdd, &[high, across]);
                let high = self.alu(builder, Alu::IAdd, &[high, down]);
                Self::join(builder, low, high)
            }
            Alu::UMulHigh => self.wide_upper_product(builder, a, b),
            Alu::SMulHigh => {
                let product = self.alu(builder, Alu::UMulHigh, &[arguments[0], arguments[1]]);
                self.signed_upper_product(builder, product, arguments[0], arguments[1])
            }
            Alu::IEqual | Alu::INotEqual => {
                let [low, high] =
                    [0, 1].map(|half| self.alu(builder, Alu::Xor, &[a[half], b[half]]));
                let apart = self.alu(builder, Alu::Or, &[low, high]);
                self.with(builder, alu, apart, 0)
            }
            Alu::ULess | Alu::SLess => {
                let is_less = self.alu(builder, alu, &[a[1], b[1]]);
                let is_same = self.alu(builder, Alu::IEqual, &[a[1], b[1]]);
                let is_low_less = self.alu(builder, Alu::ULess, &[a[0], b[0]]);
                let decides = self.alu(builder, Alu::And, &[is_same, is_low_less]);
                self.alu(builder, Alu::Or, &[is_less, decides])
            }
            _ => self.lesser_or_greater(builder, alu, arguments[0], arguments[1]),
        }
    }

    fn lesser_or_greater(&self, builder: &mut Builder, alu: Alu, a: Value, b: Value) -> Value {
        let compare = match alu {
            Alu::SMin | Alu::SMax => Alu::SLess,
            _ => Alu::ULess,
        };
        let is_less = self.alu(builder, compare, &[a, b]);
        match alu {
            Alu::SMin | Alu::UMin => self.select(builder, is_less, a, b),
            _ => self.select(builder, is_less, b, a),
        }
    }

    /// What `alu` finds in the first of two halves with a bit set, its place counted from
    /// `first`.
    fn found_in_halves(
        &self,
        builder: &mut Builder,
        alu: Alu,
        order: [Value; 2],
        first: [u64; 2],
    ) -> Value {
        let mut found = builder.integer(u32::MAX);
        for (half, first) in order.into_iter().zip(first).rev() {
            let place = self.alu(builder, alu, &[half]);
            let place = self.with(builder, Alu::IAdd, place, first);
            let is_here = self.with(builder, Alu::INotEqual, half, 0);
            found = self.select(builder, is_here, place, found);
        }
        found
    }

    fn wide_shift(
        &self,
        builder: &mut Builder,
        alu: Alu,
        [low, high]: [Value; 2],
        amount: Value,
    ) -> Value {
        let amount = self.shift_amount(builder, amount, 64);
        let whole = self.with(builder, Alu::And, amount, 32);
        let is_far = self.with(builder, Alu::INotEqual, whole, 0);
        let near = self.with(builder, Alu::And, amount, 31);
        let rest = self.with(builder, Alu::Xor, near, 31);
        let (inner, outer, filled) = match alu {
            Alu::ShiftLeft => (low, high, builder.integer(0)),
            Alu::ShiftRight => (high, low, builder.integer(0)),
            _ => (
                high,
                low,
                self.with(builder, Alu::ShiftRightSigned, high, 31),
            ),
        };
        let (back, along) = match alu {
            Alu::ShiftLeft => (Alu::ShiftRight, Alu::ShiftLeft),
            _ => (Alu::ShiftLeft, Alu::ShiftRight),
        };
        let moved = self.alu(builder, alu, &[inner, near]);
        let kept = self.alu(builder, along, &[outer, near]);
        let crossing = self.with(builder, back, inner, 1);
        let crossing = self.alu(builder, back, &[crossing, rest]);
        let both = self.alu(builder, Alu::Or, &[kept, crossing]);
        let outer = self.select(builder, is_far, moved, both);
        let inner = self.select(builder, is_far, filled, moved);
        match alu {
            Alu::ShiftLeft => Self::join(builder, inner, outer),
            _ => Self::join(builder, outer, inner),
        }
    }

    fn wide_upper_product(&self, builder: &mut Builder, a: [Value; 2], b: [Value; 2]) -> Value {
        let [_, least] = self.full_product(builder, a[0], b[0]);
        let across = self.full_product(builder, a[0], b[1]);
        let down = self.full_product(builder, a[1], b[0]);
        let most = self.full_product(builder, a[1], b[1]);
        let mut middle = Self::wide_from(builder, least);
        for low in [across[0], down[0]] {
            let low = Self::wide_from(builder, low);
            middle = self.alu(builder, Alu::IAdd, &[middle, low]);
        }
        let carried = builder.alu(Alu::High, &[middle]);
        let mut product = Self::join(builder, most[0], most[1]);
        for more in [across[1], down[1], carried] {
            let more = Self::wide_from(builder, more);
            product = self.alu(builder, Alu::IAdd, &[product, more]);
        }
        product
    }

    /// The upper half of a signed product from that of the same bits unsigned.
    fn signed_upper_product(
        &self,
        builder: &mut Builder,
        mut product: Value,
        a: Value,
        b: Value,
    ) -> Value {
        for (sign, other) in [(a, b), (b, a)] {
            let zero = builder.constant(0, builder.width(sign));
            let is_negative = self.alu(builder, Alu::SLess, &[sign, zero]);
            let more = self.select(builder, is_negative, other, zero);
            product = self.alu(builder, Alu::ISub, &[product, more]);
        }
        product
    }

    fn whole(&self, builder: &mut Builder, alu: Alu, arguments: &[Value], to: Width) -> Value {
        let a = arguments[0];
        match alu {
            Alu::ISub => {
                let others = self.alu(builder, Alu::Not, &[arguments[1]]);
                let negated = self.with(builder, Alu::IAdd, others, 1);
                self.alu(builder, Alu::IAdd, &[a, negated])
            }
            Alu::INeg => {
                let zero = builder.integer(0);
                self.alu(builder, Alu::ISub, &[zero, a])
            }
            Alu::UMulHigh => self.upper_product(builder, a, arguments[1]),
            Alu::SMulHigh => {
                let product = self.alu(builder, Alu::UMulHigh, &[a, arguments[1]]);
                self.signed_upper_product(builder, product, a, arguments[1])
            }
            Alu::UDiv | Alu::URem | Alu::SDiv | Alu::SRem => {
                self.divide(builder, alu, a, arguments[1])
            }
            Alu::UMin | Alu::UMax | Alu::SMin | Alu::SMax => {
                self.lesser_or_greater(builder, alu, a, arguments[1])
            }
            Alu::BitCount => self.count_bits(builder, a),
            Alu::BitReverse => self.reverse_bits(builder, a),
            Alu::FindLowest => {
                let negated = self.alu(builder, Alu::INeg, &[a]);
                let lowest = self.alu(builder, Alu::And, &[a, negated]);
                self.alu(builder, Alu::FindHighest, &[lowest])
            }
            Alu::FindHighest => {
                let mut below = a;
                for step in [1, 2, 4, 8, 16] {
                    let moved = self.with(builder, Alu::ShiftRight, below, step);
                    below = self.alu(builder, Alu::Or, &[below, moved]);
                }
                let count = self.alu(builder, Alu::BitCount, &[below]);
                self.with(builder, Alu::IAdd, count, u64::from(u32::MAX))
            }
            Alu::FindHighestSigned => {
                let sign = self.with(builder, Alu::ShiftRightSigned, a, 31);
                let differing = self.alu(builder, Alu::Xor, &[a, sign]);
                self.alu(builder, Alu::FindHighest, &[differing])
            }
            Alu::ExtractUnsigned | Alu::ExtractSigned => self.extract(builder, alu, arguments),
            _ => builder.alu_to(alu, arguments, to),
        }
    }

    /// A bit field, moved to the top and back down.
    fn extract(&self, builder: &mut Builder, alu: Alu, arguments: &[Value]) -> Value {
        let value = arguments[0];
        let bits = builder.width(value).bits();
        let (at, count) = self.field_within(builder, arguments[1], arguments[2], bits);
        let all = builder.integer(bits);
        let above = self.alu(builder, Alu::ISub, &[all, count]);
        let before = self.alu(builder, Alu::ISub, &[above, at]);
        let raised = self.shift_amount(builder, before, bits);
        let top = self.alu(builder, Alu::ShiftLeft, &[value, raised]);
        let down = match alu {
            Alu::ExtractSigned => Alu::ShiftRightSigned,
            _ => Alu::ShiftRight,
        };
        let lowered = self.shift_amount(builder, above, bits);
        let field = self.alu(builder, down, &[top, lowered]);
        let is_empty = self.with(builder, Alu::IEqual, count, 0);
        let zero = builder.constant(0, builder.width(value));
        self.select(builder, is_empty, zero, field)
    }

    /// The upper half of a 32-bit product, from the products of 16-bit halves.
    fn upper_product(&self, builder: &mut Builder, a: Value, b: Value) -> Value {
        let split = |builder: &mut Builder, value: Value| {
            let low = self.with(builder, Alu::And, value, 0xffff);
            let high = self.with(builder, Alu::ShiftRight, value, 16);
            [low, high]
        };
        let [a, b] = [a, b].map(|value| split(builder, value));
        let times =
            |builder: &mut Builder, a: Value, b: Value| self.alu(builder, Alu::IMul, &[a, b]);
        let least = times(builder, a[0], b[0]);
        let across = times(builder, a[0], b[1]);
        let down = times(builder, a[1], b[0]);
        let most = times(builder, a[1], b[1]);
        let carried = self.with(builder, Alu::ShiftRight, least, 16);
        let middle = self.alu(builder, Alu::IAdd, &[down, carried]);
        let [low, high] = split(builder, middle);
        let further = self.alu(builder, Alu::IAdd, &[across, low]);
        let further = self.with(builder, Alu::ShiftRight, further, 16);
        let sum = self.alu(builder, Alu::IAdd, &[most, high]);
        self.alu(builder, Alu::IAdd, &[sum, further])
    }

    fn count_bits(&self, builder: &mut Builder, value: Value) -> Value {
        let half = self.with(builder, Alu::ShiftRight, value, 1);
        let half = self.with(builder, Alu::And, half, 0x5555_5555);
        let twos = self.alu(builder, Alu::ISub, &[value, half]);
        let low = self.with(builder, Alu::And, twos, 0x3333_3333);
        let high = self.with(builder, Alu::ShiftRight, twos, 2);
        let high = self.with(builder, Alu::And, high, 0x3333_3333);
        let fours = self.alu(builder, Alu::IAdd, &[low, high]);
        let next = self.with(builder, Alu::ShiftRight, fours, 4);
        let eights = self.alu(builder, Alu::IAdd, &[fours, next]);
        let eights = self.with(builder, Alu::And, eights, 0x0f0f_0f0f);
        let sum = self.with(builder, Alu::IMul, eights, 0x0101_0101);
        self.with(builder, Alu::ShiftRight, sum, 24)
    }

    fn reverse_bits(&self, builder: &mut Builder, value: Value) -> Value {
        let steps = [
            (1, 0x5555_5555),
            (2, 0x3333_3333),
            (4, 0x0f0f_0f0f),
            (8, 0x00ff_00ff),
            (16, 0x0000_ffff),
        ];
        let mut reversed = value;
        for (step, mask) in steps {
            let down = self.with(builder, Alu::ShiftRight, reversed, step);
            let down = self.with(builder, Alu::And, down, mask);
            let up = self.with(builder, Alu::And, reversed, mask);
            let up = self.with(builder, Alu::ShiftLeft, up, step);
            reversed = self.alu(builder, Alu::Or, &[down, up]);
        }
        reversed
    }

    /// A division the machine does for divisors that aren't zero and quotients that fit.
    pub(super) fn guarded_division(
        &self,
        builder: &mut Builder,
        alu: Alu,
        a: Value,
        b: Value,
    ) -> Value {
        let width = builder.width(a);
        let is_plain = |known: u64| known != 0 && (!is_signed(alu) || known != width.mask());
        if builder.known(b).is_some_and(is_plain) {
            return builder.alu(alu, &[a, b]);
        }
        let [one, all] = [1, u64::MAX].map(|bits| builder.constant(bits, width));
        let is_zero = self.with(builder, Alu::IEqual, b, 0);
        let mut divisor = self.select(builder, is_zero, one, b);
        let mut instead = None;
        if is_signed(alu) {
            let is_minus_one = self.alu(builder, Alu::IEqual, &[b, all]);
            divisor = self.select(builder, is_minus_one, one, divisor);
            let quotient = match alu {
                Alu::SDiv => self.alu(builder, Alu::INeg, &[a]),
                _ => builder.constant(0, width),
            };
            instead = Some((is_minus_one, quotient));
        }
        let mut result = builder.alu(alu, &[a, divisor]);
        if let Some((is_minus_one, quotient)) = instead {
            result = self.select(builder, is_minus_one, quotient, result);
        }
        self.select(builder, is_zero, all, result)
    }

    /// A division written out; by zero it gives all ones.
    fn divide(&self, builder: &mut Builder, alu: Alu, a: Value, b: Value) -> Value {
        let result = match is_signed(alu) {
            true => {
                let top = u64::from(builder.width(a).bits() - 1);
                let [a_sign, b_sign] =
                    [a, b].map(|value| self.with(builder, Alu::ShiftRightSigned, value, top));
                let with_sign = |builder: &mut Builder, value: Value, sign: Value| {
                    let flipped = self.alu(builder, Alu::Xor, &[value, sign]);
                    self.alu(builder, Alu::ISub, &[flipped, sign])
                };
                let a = with_sign(builder, a, a_sign);
                let b = with_sign(builder, b, b_sign);
                let [quotient, rest] = self.divide_unsigned(builder, a, b);
                match alu {
                    Alu::SDiv => {
                        let sign = self.alu(builder, Alu::Xor, &[a_sign, b_sign]);
                        with_sign(builder, quotient, sign)
                    }
                    _ => with_sign(builder, rest, a_sign),
                }
            }
            false => {
                let [quotient, rest] = self.divide_unsigned(builder, a, b);
                match alu {
                    Alu::UDiv => quotient,
                    _ => rest,
                }
            }
        };
        if builder.known(b).is_some_and(|known| known != 0) {
            return result;
        }
        let is_zero = self.with(builder, Alu::IEqual, b, 0);
        let all = builder.constant(u64::MAX, builder.width(a));
        self.select(builder, is_zero, all, result)
    }

    /// The quotient and the rest of two unsigned integers of the same width; anything for a zero
    /// divisor.
    fn divide_unsigned(&self, builder: &mut Builder, a: Value, b: Value) -> [Value; 2] {
        if let Some(known) = builder.known(b)
            && known != 0
        {
            if known.is_power_of_two() {
                let places = u64::from(known.trailing_zeros());
                let quotient = self.with(builder, Alu::ShiftRight, a, places);
                return [quotient, self.with(builder, Alu::And, a, known - 1)];
            }
            if builder.width(a) == Width::W32 {
                let quotient = self.divide_by_constant(builder, a, known);
                let product = self.alu(builder, Alu::IMul, &[quotient, b]);
                return [quotient, self.alu(builder, Alu::ISub, &[a, product])];
            }
        }
        match builder.width(a) {
            Width::W64 => self.divide_wide(builder, a, b),
            _ => self.divide_by_reciprocal(builder, a, b),
        }
    }

    /// Multiplies by a reciprocal of 33 bits, after Granlund and Montgomery.
    fn divide_by_constant(&self, builder: &mut Builder, a: Value, divisor: u64) -> Value {
        let places = u64::BITS - (divisor - 1).leading_zeros();
        let factor = (((1u64 << places) - divisor) << 32) / divisor + 1;
        let factor = builder.constant(factor, Width::W32);
        let product = self.alu(builder, Alu::UMulHigh, &[a, factor]);
        let rest = self.alu(builder, Alu::ISub, &[a, product]);
        let half = self.with(builder, Alu::ShiftRight, rest, 1);
        let sum = self.alu(builder, Alu::IAdd, &[product, half]);
        self.with(builder, Alu::ShiftRight, sum, u64::from(places - 1))
    }

    /// Starts from a float reciprocal, makes it better once, and corrects the quotient, which is
    /// at most two too small.
    fn divide_by_reciprocal(&self, builder: &mut Builder, a: Value, b: Value) -> [Value; 2] {
        let divisor = builder.alu_to(Alu::UToF, &[b], Width::W32);
        let reciprocal = self.alu(builder, Alu::FReciprocal, &[divisor]);
        let scale = builder.constant(SCALE_BELOW_ALL, Width::W32);
        let scaled = builder.fmul(reciprocal, scale);
        let guess = builder.alu_to(Alu::FToU, &[scaled], Width::W32);
        let negated = self.alu(builder, Alu::INeg, &[b]);
        let error = self.alu(builder, Alu::IMul, &[negated, guess]);
        let step = self.alu(builder, Alu::UMulHigh, &[guess, error]);
        let guess = self.alu(builder, Alu::IAdd, &[guess, step]);
        let mut quotient = self.alu(builder, Alu::UMulHigh, &[a, guess]);
        let product = self.alu(builder, Alu::IMul, &[quotient, b]);
        let mut rest = self.alu(builder, Alu::ISub, &[a, product]);
        for _ in 0..2 {
            let is_less = self.alu(builder, Alu::ULess, &[rest, b]);
            let more = self.with(builder, Alu::IAdd, quotient, 1);
            let less = self.alu(builder, Alu::ISub, &[rest, b]);
            quotient = self.select(builder, is_less, quotient, more);
            rest = self.select(builder, is_less, rest, less);
        }
        [quotient, rest]
    }

    /// Divides 64-bit integers as 32-bit ones when both fit, and else a bit at a time.
    fn divide_wide(&self, builder: &mut Builder, a: Value, b: Value) -> [Value; 2] {
        let [a_low, a_high] = Self::halves(builder, a);
        let [b_low, b_high] = Self::halves(builder, b);
        let highs = self.alu(builder, Alu::Or, &[a_high, b_high]);
        let is_small = self.with(builder, Alu::IEqual, highs, 0);
        builder.begin_if(is_small);
        let small = self
            .divide_by_reciprocal(builder, a_low, b_low)
            .map(|value| Self::wide_from(builder, value));
        builder.effect(crate::ir::Kind::Yield(small.to_vec()));
        builder.begin_else();
        let [zero, count] = [0, 64].map(|number| builder.integer(number));
        let rest = Self::join(builder, zero, zero);
        let (again, values) = builder.begin_loop(alloc::vec![a, rest, count]);
        let [quotient, rest, left] = [0, 1, 2].map(|at| crate::ir::Value(values.first.0 + at));
        let top = {
            let [_, high] = Self::halves(builder, quotient);
            self.with(builder, Alu::ShiftRight, high, 31)
        };
        let [_, rest_high] = Self::halves(builder, rest);
        let overflow = self.with(builder, Alu::ShiftRight, rest_high, 31);
        let quotient = self.alu(builder, Alu::IAdd, &[quotient, quotient]);
        let rest = self.alu(builder, Alu::IAdd, &[rest, rest]);
        let next = Self::wide_from(builder, top);
        let rest = self.alu(builder, Alu::Or, &[rest, next]);
        let is_less = self.alu(builder, Alu::ULess, &[rest, b]);
        let is_past = self.with(builder, Alu::INotEqual, overflow, 0);
        let is_within = builder.not(is_past);
        let is_less = builder.alu(Alu::And, &[is_less, is_within]);
        let less = self.alu(builder, Alu::ISub, &[rest, b]);
        let rest = self.select(builder, is_less, rest, less);
        let [no, one] = [0, 1].map(|number| builder.integer(number));
        let bit = self.select(builder, is_less, no, one);
        let bit = Self::wide_from(builder, bit);
        let quotient = self.alu(builder, Alu::Or, &[quotient, bit]);
        let left = self.with(builder, Alu::IAdd, left, u64::from(u32::MAX));
        let goes_on = self.with(builder, Alu::INotEqual, left, 0);
        builder.begin_if(goes_on);
        builder.branch(again, alloc::vec![quotient, rest, left]);
        builder.end();
        builder.effect(crate::ir::Kind::Yield(alloc::vec![quotient, rest]));
        let found = builder.end_with([Width::W64; 2]);
        let found: alloc::vec::Vec<Value> = found.iter().collect();
        builder.effect(crate::ir::Kind::Yield(found));
        let found = builder.end_with([Width::W64; 2]);
        [found.first, Value(found.first.0 + 1)]
    }
}
