//! Doubles for a GPU without any, computed with integers, and rounding to any float format.
//! OpenGL has had doubles since version 4.0, so every GPU needs them.

use super::Lowerer;
use super::floats::Format;
use crate::builder::Builder;
use crate::ir::{Alu, Kind, Value, Width};

const DOUBLE: Format = Format::of(Width::W64);
const TOP_BIT: u64 = 1 << 63;

/// A float taken apart: its value is `significand / 2^63 * 2^(exponent - bias)`.
#[derive(Clone, Copy)]
struct Parts {
    is_negative: Value,
    /// As stored, or below zero for a float too small for a normal one; 32 bits.
    exponent: Value,
    /// 64 bits, the highest one set unless the float is zero.
    significand: Value,
    is_zero: Value,
    is_infinite: Value,
    is_nonnumber: Value,
}

impl Lowerer<'_> {
    fn any(&self, builder: &mut Builder, a: Value, b: Value) -> Value {
        self.alu(builder, Alu::Or, &[a, b])
    }

    fn both(&self, builder: &mut Builder, a: Value, b: Value) -> Value {
        self.alu(builder, Alu::And, &[a, b])
    }

    fn is_negative(&self, builder: &mut Builder, value: Value, format: Format) -> Value {
        let sign = self.with(builder, Alu::And, value, format.sign());
        self.with(builder, Alu::INotEqual, sign, 0)
    }

    /// How far `value`, 64 bits, moves up to have its highest bit set.
    fn leading_zeros(&self, builder: &mut Builder, value: Value) -> Value {
        let highest = self.alu(builder, Alu::FindHighest, &[value]);
        let top = builder.integer(63);
        self.alu(builder, Alu::ISub, &[top, highest])
    }

    fn take_apart(&self, builder: &mut Builder, value: Value) -> Parts {
        let format = Format::of(builder.width(value));
        let field = self.exponent_field(builder, value, format);
        let bits = self.alu_to(builder, Alu::UToU, &[value], Width::W64);
        let fraction = self.with(builder, Alu::And, bits, (1 << format.fraction) - 1);
        let is_small = self.with(builder, Alu::IEqual, field, 0);
        let one = self.with(builder, Alu::Or, fraction, 1 << format.fraction);
        let whole = self.select(builder, is_small, fraction, one);
        let raised = u64::from(63 - format.fraction);
        let whole = self.with(builder, Alu::ShiftLeft, whole, raised);
        let zeros = self.leading_zeros(builder, whole);
        let significand = self.alu(builder, Alu::ShiftLeft, &[whole, zeros]);
        let field_kept = self.with(builder, Alu::UMax, field, 1);
        let exponent = self.alu(builder, Alu::ISub, &[field_kept, zeros]);
        let is_special = self.with(builder, Alu::IEqual, field, u64::from(format.greatest));
        let has_fraction = self.with(builder, Alu::INotEqual, fraction, 0);
        let has_none = builder.not(has_fraction);
        Parts {
            is_negative: self.is_negative(builder, value, format),
            exponent,
            significand,
            is_zero: self.both(builder, is_small, has_none),
            is_infinite: self.both(builder, is_special, has_none),
            is_nonnumber: self.both(builder, is_special, has_fraction),
        }
    }

    /// `value` moved down by `amount` places, 32 bits, its lowest bit set when a set bit fell
    /// off.
    fn shift_sticky(&self, builder: &mut Builder, value: Value, amount: Value) -> Value {
        let is_far = {
            let last = builder.integer(63);
            self.alu(builder, Alu::ULess, &[last, amount])
        };
        let moved = self.alu(builder, Alu::ShiftRight, &[value, amount]);
        let back = self.alu(builder, Alu::ShiftLeft, &[moved, amount]);
        let has_lost = self.alu(builder, Alu::INotEqual, &[back, value]);
        let sticky = self.alu_to(builder, Alu::UToU, &[has_lost], Width::W64);
        let near = self.alu(builder, Alu::Or, &[moved, sticky]);
        let is_set = self.with(builder, Alu::INotEqual, value, 0);
        let far = self.alu_to(builder, Alu::UToU, &[is_set], Width::W64);
        self.select(builder, is_far, far, near)
    }

    /// The float of `format` nearest to a significand with its highest bit set and an exponent
    /// counted from the format's bias; ties go to the even one.
    fn round(
        &self,
        builder: &mut Builder,
        is_negative: Value,
        exponent: Value,
        significand: Value,
        format: Format,
    ) -> Value {
        let one = builder.integer(1);
        let is_small = self.alu(builder, Alu::SLess, &[exponent, one]);
        let further = self.alu(builder, Alu::ISub, &[one, exponent]);
        let lowered = self.shift_sticky(builder, significand, further);
        let significand = self.select(builder, is_small, lowered, significand);
        let field = self.with(builder, Alu::IAdd, exponent, u64::from(u32::MAX));
        let zero = builder.integer(0);
        let field = self.select(builder, is_small, zero, field);
        let field = self.with(builder, Alu::UMin, field, u64::from(format.greatest));

        let dropped = 63 - format.fraction;
        let half = 1u64 << (dropped - 1);
        let kept = self.with(builder, Alu::ShiftRight, significand, u64::from(dropped));
        let rest = self.with(builder, Alu::And, significand, (1 << dropped) - 1);
        let half = builder.constant(half, Width::W64);
        let is_above = self.alu(builder, Alu::ULess, &[half, rest]);
        let is_tie = self.alu(builder, Alu::IEqual, &[half, rest]);
        let lowest = self.with(builder, Alu::And, kept, 1);
        let is_odd = self.with(builder, Alu::INotEqual, lowest, 0);
        let goes_up = self.both(builder, is_tie, is_odd);
        let goes_up = self.any(builder, is_above, goes_up);
        let step = self.alu_to(builder, Alu::UToU, &[goes_up], Width::W64);
        let kept = self.alu(builder, Alu::IAdd, &[kept, step]);

        let field = self.alu_to(builder, Alu::UToU, &[field], Width::W64);
        let field = self.with(builder, Alu::ShiftLeft, field, u64::from(format.fraction));
        let bits = self.alu(builder, Alu::IAdd, &[field, kept]);
        let bits = self.with(builder, Alu::UMin, bits, format.infinity());
        self.signed(builder, is_negative, bits, format)
    }

    /// The 64-bit `bits` of a float's size with its sign, as wide as the format.
    fn signed(
        &self,
        builder: &mut Builder,
        is_negative: Value,
        bits: Value,
        format: Format,
    ) -> Value {
        let [sign, none] = [format.sign(), 0].map(|bits| builder.constant(bits, Width::W64));
        let sign = self.select(builder, is_negative, sign, none);
        let bits = self.alu(builder, Alu::Or, &[bits, sign]);
        self.alu_to(builder, Alu::UToU, &[bits], format.width)
    }

    /// Puts infinity, not a number and zero, each with its sign, where the arguments ask it.
    fn with_specials(
        &self,
        builder: &mut Builder,
        value: Value,
        is_negative: Value,
        [is_zero, is_infinite, is_nonnumber]: [Value; 3],
        format: Format,
    ) -> Value {
        let mut value = value;
        for (is_so, bits) in [(is_zero, 0), (is_infinite, format.infinity())] {
            let bits = builder.constant(bits, Width::W64);
            let special = self.signed(builder, is_negative, bits, format);
            value = self.select(builder, is_so, special, value);
        }
        let nonnumber = builder.constant(format.not_a_number(), format.width);
        self.select(builder, is_nonnumber, nonnumber, value)
    }

    /// A 64-bit integer and its sign as the nearest float.
    pub(super) fn from_whole(
        &self,
        builder: &mut Builder,
        is_negative: Value,
        size: Value,
        format: Format,
    ) -> Value {
        let zeros = self.leading_zeros(builder, size);
        let significand = self.alu(builder, Alu::ShiftLeft, &[size, zeros]);
        let whole = builder.integer(format.bias() + 63);
        let exponent = self.alu(builder, Alu::ISub, &[whole, zeros]);
        let float = self.round(builder, is_negative, exponent, significand, format);
        let is_zero = self.with(builder, Alu::IEqual, size, 0);
        let zero = builder.constant(0, format.width);
        self.select(builder, is_zero, zero, float)
    }

    /// The whole part of a float's size, below 2^64, as 64 bits.
    pub(super) fn whole_part(&self, builder: &mut Builder, value: Value) -> Value {
        let format = Format::of(builder.width(value));
        let parts = self.take_apart(builder, value);
        let end = builder.integer(format.bias() + 63);
        let down = self.alu(builder, Alu::ISub, &[end, parts.exponent]);
        let last = builder.integer(63);
        let is_below_one = self.alu(builder, Alu::ULess, &[last, down]);
        let whole = self.alu(builder, Alu::ShiftRight, &[parts.significand, down]);
        let zero = builder.constant(0, Width::W64);
        self.select(builder, is_below_one, zero, whole)
    }

    /// A float in another format.
    pub(super) fn reformat(&self, builder: &mut Builder, value: Value, to: Width) -> Value {
        let from = Format::of(builder.width(value));
        let format = Format::of(to);
        let parts = self.take_apart(builder, value);
        let apart = format.bias().wrapping_sub(from.bias());
        let exponent = self.with(builder, Alu::IAdd, parts.exponent, u64::from(apart));
        let float = self.round(
            builder,
            parts.is_negative,
            exponent,
            parts.significand,
            format,
        );
        self.with_specials(
            builder,
            float,
            parts.is_negative,
            [parts.is_zero, parts.is_infinite, parts.is_nonnumber],
            format,
        )
    }

    pub(super) fn soft_double(
        &self,
        builder: &mut Builder,
        alu: Alu,
        arguments: &[Value],
    ) -> Value {
        let a = arguments[0];
        match alu {
            Alu::FAdd => {
                let one = builder.float(1.0, Width::W64);
                self.fused(builder, a, one, arguments[1])
            }
            Alu::FMul => self.product(builder, a, arguments[1]),
            Alu::Fma => self.fused(builder, a, arguments[1], arguments[2]),
            Alu::FDiv => self.quotient(builder, a, arguments[1]),
            Alu::FReciprocal => {
                let one = builder.float(1.0, Width::W64);
                self.quotient(builder, one, a)
            }
            Alu::FSqrt => self.root(builder, a),
            Alu::FInverseSqrt => {
                let root = self.root(builder, a);
                let one = builder.float(1.0, Width::W64);
                self.quotient(builder, one, root)
            }
            Alu::FLoadExponent => self.load_exponent(builder, a, arguments[1]),
            Alu::FEqual | Alu::FNotEqual | Alu::FLess | Alu::FLessEqual => {
                self.compare(builder, alu, a, arguments[1])
            }
            Alu::FExp2 | Alu::FLog2 | Alu::FSin | Alu::FCos => {
                let single = self.alu_to(builder, Alu::FToF, &[a], Width::W32);
                let result = self.alu(builder, alu, &[single]);
                self.alu_to(builder, Alu::FToF, &[result], Width::W64)
            }
            _ => self
                .common(builder, alu, arguments)
                .unwrap_or_else(|| builder.alu(alu, arguments)),
        }
    }

    fn compare(&self, builder: &mut Builder, alu: Alu, a: Value, b: Value) -> Value {
        let sizes = [a, b].map(|value| self.with(builder, Alu::And, value, DOUBLE.sign() - 1));
        let infinity = builder.constant(DOUBLE.infinity(), Width::W64);
        let [a_not, b_not] = sizes.map(|size| self.alu(builder, Alu::ULess, &[infinity, size]));
        let is_unordered = self.any(builder, a_not, b_not);
        let is_ordered = builder.not(is_unordered);
        let bits = self.any(builder, sizes[0], sizes[1]);
        let are_zero = self.with(builder, Alu::IEqual, bits, 0);
        let is_same = self.alu(builder, Alu::IEqual, &[a, b]);
        let is_equal = self.any(builder, is_same, are_zero);
        let is_equal_number = self.both(builder, is_equal, is_ordered);
        match alu {
            Alu::FEqual => return is_equal_number,
            Alu::FNotEqual => return builder.not(is_equal_number),
            _ => {}
        }
        let is_negative = self.is_negative(builder, a, DOUBLE);
        let is_first = self.alu(builder, Alu::ULess, &[sizes[0], sizes[1]]);
        let is_last = self.alu(builder, Alu::ULess, &[sizes[1], sizes[0]]);
        let among_same = self.select(builder, is_negative, is_last, is_first);
        let is_other_negative = self.is_negative(builder, b, DOUBLE);
        let has_same_sign = self.alu(builder, Alu::IEqual, &[is_negative, is_other_negative]);
        let is_less = self.select(builder, has_same_sign, among_same, is_negative);
        let is_unequal = builder.not(is_equal);
        let is_less = self.both(builder, is_less, is_unequal);
        let is_less = self.both(builder, is_less, is_ordered);
        match alu {
            Alu::FLess => is_less,
            _ => self.any(builder, is_less, is_equal_number),
        }
    }

    fn product(&self, builder: &mut Builder, a: Value, b: Value) -> Value {
        let [a, b] = [a, b].map(|value| self.take_apart(builder, value));
        let is_negative = self.alu(builder, Alu::Xor, &[a.is_negative, b.is_negative]);
        let factors = [a.significand, b.significand];
        let high = self.alu(builder, Alu::UMulHigh, &factors);
        let low = self.alu(builder, Alu::IMul, &factors);
        let has_low = self.with(builder, Alu::INotEqual, low, 0);
        let sticky = self.alu_to(builder, Alu::UToU, &[has_low], Width::W64);
        let whole = self.any(builder, high, sticky);
        let top = self.with(builder, Alu::And, high, TOP_BIT);
        let is_high = self.with(builder, Alu::INotEqual, top, 0);
        let doubled = self.alu(builder, Alu::IAdd, &[whole, whole]);
        let significand = self.select(builder, is_high, whole, doubled);
        let sum = self.alu(builder, Alu::IAdd, &[a.exponent, b.exponent]);
        let bias = builder.integer(DOUBLE.bias());
        let exponent = self.alu(builder, Alu::ISub, &[sum, bias]);
        let more = self.counted(builder, is_high);
        let exponent = self.alu(builder, Alu::IAdd, &[exponent, more]);
        let float = self.round(builder, is_negative, exponent, significand, DOUBLE);
        let is_zero = self.any(builder, a.is_zero, b.is_zero);
        let is_infinite = self.any(builder, a.is_infinite, b.is_infinite);
        let is_nonnumber = self.any(builder, a.is_nonnumber, b.is_nonnumber);
        let is_unknown = self.both(builder, is_zero, is_infinite);
        let is_nonnumber = self.any(builder, is_nonnumber, is_unknown);
        self.with_specials(
            builder,
            float,
            is_negative,
            [is_zero, is_infinite, is_nonnumber],
            DOUBLE,
        )
    }

    /// A 128-bit value, its lower half first, moved down with the lost bits kept in the lowest.
    fn shift_sticky_far(
        &self,
        builder: &mut Builder,
        [low, high]: [Value; 2],
        amount: Value,
    ) -> [Value; 2] {
        let words = builder.integer(64);
        let is_near = self.alu(builder, Alu::ULess, &[amount, words]);
        let rest = self.alu(builder, Alu::ISub, &[amount, words]);
        let is_still = self.with(builder, Alu::IEqual, amount, 0);

        let moved_high = self.alu(builder, Alu::ShiftRight, &[high, amount]);
        let back = self.alu(builder, Alu::ISub, &[words, amount]);
        let crossing = self.alu(builder, Alu::ShiftLeft, &[high, back]);
        let moved_low = self.shift_sticky(builder, low, amount);
        let near_low = self.any(builder, moved_low, crossing);
        let near_low = self.select(builder, is_still, low, near_low);

        let far_low = self.shift_sticky(builder, high, rest);
        let has_low = self.with(builder, Alu::INotEqual, low, 0);
        let sticky = self.alu_to(builder, Alu::UToU, &[has_low], Width::W64);
        let far_low = self.any(builder, far_low, sticky);
        let zero = builder.constant(0, Width::W64);
        [
            self.select(builder, is_near, near_low, far_low),
            self.select(builder, is_near, moved_high, zero),
        ]
    }

    /// `a * b + c`, rounded once: the product in 128 bits and `c` moved to the same exponent.
    fn fused(&self, builder: &mut Builder, a: Value, b: Value, c: Value) -> Value {
        let given = c;
        let [a, b, c] = [a, b, c].map(|value| self.take_apart(builder, value));
        let product_negative = self.alu(builder, Alu::Xor, &[a.is_negative, b.is_negative]);
        let half = self.with(builder, Alu::ShiftRight, b.significand, 1);
        let product =
            [Alu::IMul, Alu::UMulHigh].map(|alu| self.alu(builder, alu, &[a.significand, half]));
        let sum = self.alu(builder, Alu::IAdd, &[a.exponent, b.exponent]);
        let bias = builder.integer(DOUBLE.bias());
        let product_exponent = self.alu(builder, Alu::ISub, &[sum, bias]);
        let other = [
            self.with(builder, Alu::ShiftLeft, c.significand, 62),
            self.with(builder, Alu::ShiftRight, c.significand, 2),
        ];

        let apart = self.alu(builder, Alu::ISub, &[product_exponent, c.exponent]);
        let zero = builder.integer(0);
        let is_other_larger = self.alu(builder, Alu::SLess, &[apart, zero]);
        let back = self.alu(builder, Alu::INeg, &[apart]);
        let product_down = self.select(builder, is_other_larger, back, zero);
        let other_down = self.select(builder, is_other_larger, zero, apart);
        let exponent = self.select(builder, is_other_larger, c.exponent, product_exponent);
        let product = self.shift_sticky_far(builder, product, product_down);
        let other = self.shift_sticky_far(builder, other, other_down);

        let is_apart = self.alu(builder, Alu::Xor, &[product_negative, c.is_negative]);
        let sum = self.add_far(builder, product, other);
        let less = self.subtract_far(builder, product, other);
        let more = self.subtract_far(builder, other, product);
        let is_high_less = self.alu(builder, Alu::ULess, &[product[1], other[1]]);
        let is_high_same = self.alu(builder, Alu::IEqual, &[product[1], other[1]]);
        let is_low_less = self.alu(builder, Alu::ULess, &[product[0], other[0]]);
        let is_low_less = self.both(builder, is_high_same, is_low_less);
        let is_product_less = self.any(builder, is_high_less, is_low_less);
        let whole = [0, 1].map(|half| {
            let difference = self.select(builder, is_product_less, more[half], less[half]);
            self.select(builder, is_apart, difference, sum[half])
        });
        let flips = self.both(builder, is_apart, is_product_less);
        let is_negative = self.alu(builder, Alu::Xor, &[product_negative, flips]);

        let has_no_high = self.with(builder, Alu::IEqual, whole[1], 0);
        let empty = builder.constant(0, Width::W64);
        let high = self.select(builder, has_no_high, whole[0], whole[1]);
        let low = self.select(builder, has_no_high, empty, whole[0]);
        let zeros = self.leading_zeros(builder, high);
        let raised = self.alu(builder, Alu::ShiftLeft, &[high, zeros]);
        let rest = self.with(builder, Alu::Xor, zeros, 63);
        let below = self.with(builder, Alu::ShiftRight, low, 1);
        let below = self.alu(builder, Alu::ShiftRight, &[below, rest]);
        let left = self.alu(builder, Alu::ShiftLeft, &[low, zeros]);
        let has_left = self.with(builder, Alu::INotEqual, left, 0);
        let sticky = self.alu_to(builder, Alu::UToU, &[has_left], Width::W64);
        let significand = self.any(builder, raised, below);
        let significand = self.any(builder, significand, sticky);
        let [half, none] = [64, 0].map(|number| builder.integer(number));
        let skipped = self.select(builder, has_no_high, half, none);
        let exponent = self.with(builder, Alu::IAdd, exponent, 2);
        let exponent = self.alu(builder, Alu::ISub, &[exponent, zeros]);
        let exponent = self.alu(builder, Alu::ISub, &[exponent, skipped]);
        let float = self.round(builder, is_negative, exponent, significand, DOUBLE);

        let is_product_zero = self.any(builder, a.is_zero, b.is_zero);
        let kept = self.select(builder, is_product_zero, given, float);
        let whole_bits = self.any(builder, whole[0], whole[1]);
        let is_nothing = self.with(builder, Alu::IEqual, whole_bits, 0);
        let are_both_zero = self.both(builder, is_product_zero, c.is_zero);
        let is_zero = self.any(builder, is_nothing, are_both_zero);
        let is_zero_negative = self.both(builder, product_negative, c.is_negative);

        let is_product_infinite = self.any(builder, a.is_infinite, b.is_infinite);
        let is_infinite = self.any(builder, is_product_infinite, c.is_infinite);
        let infinite_negative = self.select(
            builder,
            is_product_infinite,
            product_negative,
            c.is_negative,
        );
        let is_unknown = self.both(builder, is_product_zero, is_product_infinite);
        let opposes = self.both(builder, is_product_infinite, c.is_infinite);
        let opposes = self.both(builder, opposes, is_apart);
        let mut is_nonnumber = self.any(builder, is_unknown, opposes);
        for part in [a, b, c] {
            is_nonnumber = self.any(builder, is_nonnumber, part.is_nonnumber);
        }
        let is_sign_negative =
            self.select(builder, is_infinite, infinite_negative, is_zero_negative);
        self.with_specials(
            builder,
            kept,
            is_sign_negative,
            [is_zero, is_infinite, is_nonnumber],
            DOUBLE,
        )
    }

    fn add_far(&self, builder: &mut Builder, a: [Value; 2], b: [Value; 2]) -> [Value; 2] {
        let low = self.alu(builder, Alu::IAdd, &[a[0], b[0]]);
        let is_past = self.alu(builder, Alu::ULess, &[low, a[0]]);
        let carry = self.alu_to(builder, Alu::UToU, &[is_past], Width::W64);
        let high = self.alu(builder, Alu::IAdd, &[a[1], b[1]]);
        [low, self.alu(builder, Alu::IAdd, &[high, carry])]
    }

    fn subtract_far(&self, builder: &mut Builder, a: [Value; 2], b: [Value; 2]) -> [Value; 2] {
        let low = self.alu(builder, Alu::ISub, &[a[0], b[0]]);
        let is_below = self.alu(builder, Alu::ULess, &[a[0], b[0]]);
        let borrow = self.alu_to(builder, Alu::UToU, &[is_below], Width::W64);
        let high = self.alu(builder, Alu::ISub, &[a[1], b[1]]);
        [low, self.alu(builder, Alu::ISub, &[high, borrow])]
    }

    /// Runs `step` on `values`, all 64 bits wide, `count` times.
    fn repeat(
        &self,
        builder: &mut Builder,
        count: u32,
        values: &[Value],
        step: impl FnOnce(&mut Builder, &[Value]) -> alloc::vec::Vec<Value>,
    ) -> alloc::vec::Vec<Value> {
        let mut initial = alloc::vec![builder.integer(count)];
        initial.extend_from_slice(values);
        let (again, parameters) = builder.begin_loop(initial);
        let parameters: alloc::vec::Vec<Value> = parameters.iter().collect();
        let left = self.with(builder, Alu::IAdd, parameters[0], u64::from(u32::MAX));
        let next = step(builder, &parameters[1..]);
        let goes_on = self.with(builder, Alu::INotEqual, left, 0);
        builder.begin_if(goes_on);
        let mut handed = alloc::vec![left];
        handed.extend_from_slice(&next);
        builder.branch(again, handed);
        builder.end();
        builder.effect(Kind::Yield(next));
        let widths = core::iter::repeat_n(Width::W64, values.len());
        builder.end_with(widths).iter().collect()
    }

    /// The digits of a quotient, a bit at a time.
    fn quotient(&self, builder: &mut Builder, a: Value, b: Value) -> Value {
        const DIGITS: u32 = 56;
        let [a, b] = [a, b].map(|value| self.take_apart(builder, value));
        let is_negative = self.alu(builder, Alu::Xor, &[a.is_negative, b.is_negative]);
        let [dividend, divisor] = [a.significand, b.significand]
            .map(|value| self.with(builder, Alu::ShiftRight, value, 1));
        let is_less = self.alu(builder, Alu::ULess, &[dividend, divisor]);
        let doubled = self.alu(builder, Alu::IAdd, &[dividend, dividend]);
        let dividend = self.select(builder, is_less, doubled, dividend);
        let none = builder.constant(0, Width::W64);
        let found = self.repeat(builder, DIGITS, &[dividend, none], |builder, values| {
            let &[rest, digits] = values else {
                unreachable!("two values go round");
            };
            let is_below = self.alu(builder, Alu::ULess, &[rest, divisor]);
            let less = self.alu(builder, Alu::ISub, &[rest, divisor]);
            let rest = self.select(builder, is_below, rest, less);
            let rest = self.alu(builder, Alu::IAdd, &[rest, rest]);
            let digits = self.alu(builder, Alu::IAdd, &[digits, digits]);
            let with_one = self.with(builder, Alu::Or, digits, 1);
            alloc::vec![rest, self.select(builder, is_below, digits, with_one)]
        });
        let has_rest = self.with(builder, Alu::INotEqual, found[0], 0);
        let sticky = self.alu_to(builder, Alu::UToU, &[has_rest], Width::W64);
        let digits = self.with(builder, Alu::ShiftLeft, found[1], u64::from(64 - DIGITS));
        let significand = self.any(builder, digits, sticky);
        let apart = self.alu(builder, Alu::ISub, &[a.exponent, b.exponent]);
        let exponent = self.with(builder, Alu::IAdd, apart, u64::from(DOUBLE.bias()));
        let less = self.counted(builder, is_less);
        let exponent = self.alu(builder, Alu::ISub, &[exponent, less]);
        let float = self.round(builder, is_negative, exponent, significand, DOUBLE);
        let is_zero = self.any(builder, a.is_zero, b.is_infinite);
        let is_infinite = self.any(builder, a.is_infinite, b.is_zero);
        let is_nonnumber = self.any(builder, a.is_nonnumber, b.is_nonnumber);
        let is_unknown = self.both(builder, is_zero, is_infinite);
        let is_nonnumber = self.any(builder, is_nonnumber, is_unknown);
        self.with_specials(
            builder,
            float,
            is_negative,
            [is_zero, is_infinite, is_nonnumber],
            DOUBLE,
        )
    }

    /// The digits of a square root, a bit at a time from two of the number's.
    fn root(&self, builder: &mut Builder, value: Value) -> Value {
        const DIGITS: u32 = 55;
        let parts = self.take_apart(builder, value);
        let power = self.with(
            builder,
            Alu::IAdd,
            parts.exponent,
            u64::from(DOUBLE.bias().wrapping_neg()),
        );
        let odd = self.with(builder, Alu::And, power, 1);
        let is_odd = self.with(builder, Alu::INotEqual, odd, 0);
        let halved = self.with(builder, Alu::ShiftRight, parts.significand, 1);
        let number = self.select(builder, is_odd, parts.significand, halved);
        let none = builder.constant(0, Width::W64);
        let start = [number, none, none];
        let found = self.repeat(builder, DIGITS, &start, |builder, values| {
            let &[number, rest, digits] = values else {
                unreachable!("three values go round");
            };
            let pair = self.with(builder, Alu::ShiftRight, number, 62);
            let number = self.with(builder, Alu::ShiftLeft, number, 2);
            let rest = self.with(builder, Alu::ShiftLeft, rest, 2);
            let rest = self.any(builder, rest, pair);
            let trial = self.with(builder, Alu::ShiftLeft, digits, 2);
            let trial = self.with(builder, Alu::Or, trial, 1);
            let is_below = self.alu(builder, Alu::ULess, &[rest, trial]);
            let less = self.alu(builder, Alu::ISub, &[rest, trial]);
            let digits = self.alu(builder, Alu::IAdd, &[digits, digits]);
            let with_one = self.with(builder, Alu::Or, digits, 1);
            alloc::vec![
                number,
                self.select(builder, is_below, rest, less),
                self.select(builder, is_below, digits, with_one),
            ]
        });
        let has_rest = self.with(builder, Alu::INotEqual, found[1], 0);
        let sticky = self.alu_to(builder, Alu::UToU, &[has_rest], Width::W64);
        let digits = self.with(builder, Alu::ShiftLeft, found[2], u64::from(64 - DIGITS));
        let significand = self.any(builder, digits, sticky);
        let half = self.with(builder, Alu::ShiftRightSigned, power, 1);
        let exponent = self.with(builder, Alu::IAdd, half, u64::from(DOUBLE.bias()));
        let float = self.round(builder, parts.is_negative, exponent, significand, DOUBLE);
        let is_positive = builder.not(parts.is_zero);
        let is_unknown = self.both(builder, parts.is_negative, is_positive);
        let is_nonnumber = self.any(builder, parts.is_nonnumber, is_unknown);
        self.with_specials(
            builder,
            float,
            parts.is_negative,
            [parts.is_zero, parts.is_infinite, is_nonnumber],
            DOUBLE,
        )
    }
}
