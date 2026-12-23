//! Conversions, and what floats lack: halves through single floats, quotients, roots, powers of
//! two and rounding, and the doubles of a GPU that only adds and multiplies them.

use super::Lowerer;
use crate::builder::Builder;
use crate::ir::{Alu, Value, Width};

/// Two to the power 96: past it a reciprocal is too small for a normal float.
const LARGE_DIVISOR: f64 = 79_228_162_514_264_337_593_543_950_336.0;
const SMALLER: f64 = 1.0 / 4_294_967_296.0;

/// How a float's bits are laid out.
#[derive(Debug, Clone, Copy)]
pub(super) struct Format {
    pub width: Width,
    /// The bits after the point.
    pub fraction: u32,
    /// The exponent with all its bits set: infinities and what isn't a number.
    pub greatest: u32,
}

impl Format {
    pub(super) const fn of(width: Width) -> Self {
        let (fraction, greatest) = match width {
            Width::W64 => (52, 0x7ff),
            Width::W32 => (23, 0xff),
            _ => (10, 0x1f),
        };
        Self {
            width,
            fraction,
            greatest,
        }
    }

    pub(super) const fn bias(self) -> u32 {
        self.greatest >> 1
    }

    /// The bits of infinity.
    pub(super) const fn infinity(self) -> u64 {
        (self.greatest as u64) << self.fraction
    }

    pub(super) const fn sign(self) -> u64 {
        1 << (self.width.bits() - 1)
    }

    pub(super) const fn not_a_number(self) -> u64 {
        self.infinity() | 1 << (self.fraction - 1)
    }

    /// The greatest finite float.
    fn most(self) -> f64 {
        crate::fold::float_value(self.infinity() - 1, self.width)
    }
}

impl Lowerer<'_> {
    /// Whether the machine adds and multiplies doubles.
    pub(super) fn has_doubles(&self) -> bool {
        let wide = Width::W64;
        self.machine.computes(Alu::FMul, wide, wide) != super::Ability::No
    }

    pub(super) fn is_nonnumber(&self, builder: &mut Builder, value: Value) -> Value {
        self.alu(builder, Alu::FNotEqual, &[value, value])
    }

    pub(super) fn float_with(
        &self,
        builder: &mut Builder,
        alu: Alu,
        value: Value,
        other: f64,
    ) -> Value {
        let other = builder.float(other, builder.width(value));
        self.alu(builder, alu, &[value, other])
    }

    pub(super) fn float(
        &self,
        builder: &mut Builder,
        alu: Alu,
        arguments: &[Value],
        to: Width,
    ) -> Value {
        match builder.width(arguments[0]) {
            Width::W64 if self.has_doubles() => self.double(builder, alu, arguments),
            Width::W64 => self.soft_double(builder, alu, arguments),
            Width::W32 => self.single(builder, alu, arguments, to),
            _ => self.through_singles(builder, alu, arguments, to),
        }
    }

    /// `alu` of half floats or doubles, computed with single ones.
    fn through_singles(
        &self,
        builder: &mut Builder,
        alu: Alu,
        arguments: &[Value],
        to: Width,
    ) -> Value {
        let mut singles = [arguments[0]; 3];
        for (place, (single, &argument)) in singles.iter_mut().zip(arguments).enumerate() {
            *single = match alu == Alu::FLoadExponent && place == 1 {
                true => argument,
                false => self.alu_to(builder, Alu::FToF, &[argument], Width::W32),
            };
        }
        let result = self.alu(builder, alu, &singles[..arguments.len()]);
        match to {
            Width::W16 | Width::W64 if alu != Alu::FExponent => {
                self.alu_to(builder, Alu::FToF, &[result], to)
            }
            _ => result,
        }
    }

    fn single(&self, builder: &mut Builder, alu: Alu, arguments: &[Value], to: Width) -> Value {
        let a = arguments[0];
        match alu {
            Alu::FDiv => {
                let size = self.alu(builder, Alu::FAbs, &[arguments[1]]);
                let is_large = {
                    let limit = builder.float(LARGE_DIVISOR, Width::W32);
                    self.alu(builder, Alu::FLess, &[limit, size])
                };
                let [smaller, one] = [SMALLER, 1.0].map(|scale| builder.float(scale, Width::W32));
                let scale = self.select(builder, is_large, smaller, one);
                let divisor = self.alu(builder, Alu::FMul, &[arguments[1], scale]);
                let reciprocal = builder.alu(Alu::FReciprocal, &[divisor]);
                let quotient = self.alu(builder, Alu::FMul, &[a, reciprocal]);
                self.alu(builder, Alu::FMul, &[quotient, scale])
            }
            Alu::FReciprocal => {
                let one = builder.float(1.0, Width::W32);
                builder.alu(Alu::FDiv, &[one, a])
            }
            Alu::FSqrt => {
                let inverse = builder.alu(Alu::FInverseSqrt, &[a]);
                let root = self.alu(builder, Alu::FMul, &[a, inverse]);
                let is_zero = self.float_with(builder, Alu::FEqual, a, 0.0);
                let is_infinite = self.float_with(builder, Alu::FEqual, a, f64::INFINITY);
                let is_own = self.alu(builder, Alu::Or, &[is_zero, is_infinite]);
                self.select(builder, is_own, a, root)
            }
            Alu::FInverseSqrt => {
                let root = builder.alu(Alu::FSqrt, &[a]);
                self.alu(builder, Alu::FReciprocal, &[root])
            }
            Alu::FLoadExponent => self.load_exponent(builder, a, arguments[1]),
            _ => self
                .common(builder, alu, arguments)
                .unwrap_or_else(|| builder.alu_to(alu, arguments, to)),
        }
    }

    /// What is written the same way for single floats and doubles.
    pub(super) fn common(
        &self,
        builder: &mut Builder,
        alu: Alu,
        arguments: &[Value],
    ) -> Option<Value> {
        let a = arguments[0];
        let format = Format::of(builder.width(a));
        Some(match alu {
            Alu::FMulZero => {
                let product = self.alu(builder, Alu::FMul, arguments);
                let mut is_zero = builder.truth(false);
                for &factor in arguments {
                    let is_this = self.float_with(builder, Alu::FEqual, factor, 0.0);
                    is_zero = self.alu(builder, Alu::Or, &[is_zero, is_this]);
                }
                let zero = builder.float(0.0, format.width);
                self.select(builder, is_zero, zero, product)
            }
            Alu::FNeg => self.with(builder, Alu::Xor, a, format.sign()),
            Alu::FAbs => self.with(builder, Alu::And, a, format.sign() - 1),
            Alu::FSaturate => {
                let raised = self.float_with(builder, Alu::FMax, a, 0.0);
                self.float_with(builder, Alu::FMin, raised, 1.0)
            }
            Alu::FMin | Alu::FMax => {
                let b = arguments[1];
                let order = match alu {
                    Alu::FMin => [a, b],
                    _ => [b, a],
                };
                let is_first = self.alu(builder, Alu::FLess, &order);
                let is_only = self.is_nonnumber(builder, b);
                let is_first = self.alu(builder, Alu::Or, &[is_first, is_only]);
                self.select(builder, is_first, a, b)
            }
            Alu::FFraction => {
                let whole = self.alu(builder, Alu::FFloor, &[a]);
                let negated = self.alu(builder, Alu::FNeg, &[whole]);
                self.alu(builder, Alu::FAdd, &[a, negated])
            }
            Alu::FFloor => {
                let whole = self.alu(builder, Alu::FTruncate, &[a]);
                let below = self.float_with(builder, Alu::FAdd, whole, -1.0);
                let is_above = self.alu(builder, Alu::FLess, &[a, whole]);
                self.select(builder, is_above, below, whole)
            }
            Alu::FCeil => {
                let negated = self.alu(builder, Alu::FNeg, &[a]);
                let floor = self.alu(builder, Alu::FFloor, &[negated]);
                self.alu(builder, Alu::FNeg, &[floor])
            }
            Alu::FTruncate => self.truncate(builder, a, format),
            Alu::FRoundEven => self.round_even(builder, a, format),
            Alu::FSignificand => self.split_exponent(builder, a, format).0,
            Alu::FExponent => self.split_exponent(builder, a, format).1,
            _ => return None,
        })
    }

    /// The exponent field of `value`, as 32 bits.
    pub(super) fn exponent_field(
        &self,
        builder: &mut Builder,
        value: Value,
        format: Format,
    ) -> Value {
        let (word, at) = match format.width {
            Width::W64 => (builder.alu(Alu::High, &[value]), format.fraction - 32),
            Width::W32 => (value, format.fraction),
            _ => {
                let word = self.alu_to(builder, Alu::UToU, &[value], Width::W32);
                (word, format.fraction)
            }
        };
        let field = self.with(builder, Alu::ShiftRight, word, u64::from(at));
        self.with(builder, Alu::And, field, u64::from(format.greatest))
    }

    /// Drops the bits after the point by a mask as long as the exponent leaves them.
    fn truncate(&self, builder: &mut Builder, value: Value, format: Format) -> Value {
        let field = self.exponent_field(builder, value, format);
        let bias = builder.integer(format.bias());
        let places = self.alu(builder, Alu::ISub, &[field, bias]);
        let is_below_one = self.alu(builder, Alu::ULess, &[field, bias]);
        let fraction = builder.constant((1 << format.fraction) - 1, format.width);
        let end = builder.integer(format.fraction);
        let is_whole = self.alu(builder, Alu::SLess, &[places, end]);
        let after = self.alu(builder, Alu::ShiftRight, &[fraction, places]);
        let kept = self.alu(builder, Alu::Not, &[after]);
        let cut = self.alu(builder, Alu::And, &[value, kept]);
        let signed_zero = self.with(builder, Alu::And, value, format.sign());
        let whole = self.select(builder, is_whole, cut, value);
        self.select(builder, is_below_one, signed_zero, whole)
    }

    /// Adds and takes away a number so large that no bit after the point is left.
    fn round_even(&self, builder: &mut Builder, value: Value, format: Format) -> Value {
        let before = builder.set_exact(true);
        let large = (1u64 << format.fraction) as f64;
        let size = self.alu(builder, Alu::FAbs, &[value]);
        let sum = self.float_with(builder, Alu::FAdd, size, large);
        let rounded = self.float_with(builder, Alu::FAdd, sum, -large);
        let sign = self.with(builder, Alu::And, value, format.sign());
        let rounded = self.alu(builder, Alu::Or, &[rounded, sign]);
        let is_small = self.float_with(builder, Alu::FLess, size, large);
        builder.set_exact(before);
        self.select(builder, is_small, rounded, value)
    }

    /// The significand of `value`, between a half and one, and its exponent; what has none is
    /// its own significand with exponent zero.
    fn split_exponent(
        &self,
        builder: &mut Builder,
        value: Value,
        format: Format,
    ) -> (Value, Value) {
        let raise = format.fraction + 1;
        let field = self.exponent_field(builder, value, format);
        let is_small = self.with(builder, Alu::IEqual, field, 0);
        let larger = self.float_with(builder, Alu::FMul, value, (1u64 << raise) as f64);
        let scaled = self.select(builder, is_small, larger, value);
        let field = self.exponent_field(builder, scaled, format);
        let none = builder.integer(0);
        let raised = builder.integer(raise);
        let raised = self.select(builder, is_small, raised, none);
        let offset = builder.integer(format.bias() - 1);
        let exponent = self.alu(builder, Alu::ISub, &[field, offset]);
        let exponent = self.alu(builder, Alu::ISub, &[exponent, raised]);
        let bits = self.with(builder, Alu::And, scaled, !format.infinity());
        let half = u64::from(format.bias() - 1) << format.fraction;
        let significand = self.with(builder, Alu::Or, bits, half);
        let is_zero = self.with(builder, Alu::IEqual, field, 0);
        let is_special = self.with(builder, Alu::IEqual, field, u64::from(format.greatest));
        let is_own = self.alu(builder, Alu::Or, &[is_zero, is_special]);
        (
            self.select(builder, is_own, value, significand),
            self.select(builder, is_own, none, exponent),
        )
    }

    /// Multiplies by a power of two in two steps, each of which a float can hold.
    pub(super) fn load_exponent(
        &self,
        builder: &mut Builder,
        value: Value,
        exponent: Value,
    ) -> Value {
        let format = Format::of(builder.width(value));
        let exponent = match builder.width(exponent) {
            Width::W32 => exponent,
            Width::W64 => {
                let [least, most] =
                    [-1 << 16, 1i64 << 16].map(|limit| builder.constant(limit as u64, Width::W64));
                let kept = self.alu(builder, Alu::SMax, &[exponent, least]);
                let kept = self.alu(builder, Alu::SMin, &[kept, most]);
                builder.alu(Alu::Low, &[kept])
            }
            _ => self.alu_to(builder, Alu::SToS, &[exponent], Width::W32),
        };
        let bias = format.bias();
        let least = 0u32.wrapping_sub(2 * (bias - 1));
        let kept = self.with(builder, Alu::SMax, exponent, u64::from(least));
        let kept = self.with(builder, Alu::SMin, kept, u64::from(2 * bias));
        let first = self.with(builder, Alu::ShiftRightSigned, kept, 1);
        let second = self.alu(builder, Alu::ISub, &[kept, first]);
        let mut product = value;
        for power in [first, second] {
            let field = self.with(builder, Alu::IAdd, power, u64::from(bias));
            let factor = match format.width {
                Width::W64 => {
                    let high = self.with(builder, Alu::ShiftLeft, field, 20);
                    let zero = builder.integer(0);
                    Self::join(builder, zero, high)
                }
                _ => self.with(builder, Alu::ShiftLeft, field, u64::from(format.fraction)),
            };
            product = self.alu(builder, Alu::FMul, &[product, factor]);
        }
        product
    }

    /// Doubles of a machine that adds, multiplies and compares them.
    fn double(&self, builder: &mut Builder, alu: Alu, arguments: &[Value]) -> Value {
        let a = arguments[0];
        match alu {
            Alu::FDiv => self.divide_doubles(builder, a, arguments[1]),
            Alu::FReciprocal => {
                let one = builder.float(1.0, Width::W64);
                self.alu(builder, Alu::FDiv, &[one, a])
            }
            Alu::FSqrt | Alu::FInverseSqrt => self.root_of_double(builder, alu, a),
            Alu::FLoadExponent => self.load_exponent(builder, a, arguments[1]),
            Alu::FExp2 | Alu::FLog2 | Alu::FSin | Alu::FCos => {
                self.through_singles(builder, alu, arguments, Width::W64)
            }
            Alu::Fma => {
                let product = self.alu(builder, Alu::FMul, &[a, arguments[1]]);
                self.alu(builder, Alu::FAdd, &[product, arguments[2]])
            }
            Alu::FLessEqual => {
                let is_less = self.alu(builder, Alu::FLess, arguments);
                let is_equal = self.alu(builder, Alu::FEqual, arguments);
                self.alu(builder, Alu::Or, &[is_less, is_equal])
            }
            _ => self
                .common(builder, alu, arguments)
                .unwrap_or_else(|| builder.alu(alu, arguments)),
        }
    }

    /// Makes a single float's reciprocal of the significand better, then the quotient.
    fn divide_doubles(&self, builder: &mut Builder, a: Value, b: Value) -> Value {
        let before = builder.set_exact(true);
        let format = Format::of(Width::W64);
        let (a_part, a_exponent) = self.split_exponent(builder, a, format);
        let (b_part, b_exponent) = self.split_exponent(builder, b, format);
        let single = self.alu_to(builder, Alu::FToF, &[b_part], Width::W32);
        let guess = self.alu(builder, Alu::FReciprocal, &[single]);
        let mut reciprocal = self.alu_to(builder, Alu::FToF, &[guess], Width::W64);
        let negated = self.alu(builder, Alu::FNeg, &[b_part]);
        let one = builder.float(1.0, Width::W64);
        for _ in 0..2 {
            let error = self.alu(builder, Alu::Fma, &[negated, reciprocal, one]);
            reciprocal = self.alu(builder, Alu::Fma, &[reciprocal, error, reciprocal]);
        }
        let quotient = self.alu(builder, Alu::FMul, &[a_part, reciprocal]);
        let rest = self.alu(builder, Alu::Fma, &[negated, quotient, a_part]);
        let quotient = self.alu(builder, Alu::Fma, &[rest, reciprocal, quotient]);
        let exponent = self.alu(builder, Alu::ISub, &[a_exponent, b_exponent]);
        let quotient = self.load_exponent(builder, quotient, exponent);
        let is_plain = {
            let [a, b] = [a, b].map(|value| self.is_plain(builder, value, format));
            self.alu(builder, Alu::And, &[a, b])
        };
        let special = {
            let infinity = builder.float(f64::INFINITY, Width::W64);
            let sign = self.with(builder, Alu::And, b, format.sign());
            let infinity = self.alu(builder, Alu::Or, &[infinity, sign]);
            let is_zero = self.float_with(builder, Alu::FEqual, b, 0.0);
            let size = self.alu(builder, Alu::FAbs, &[b]);
            let is_infinite = self.float_with(builder, Alu::FEqual, size, f64::INFINITY);
            let one = builder.float(1.0, Width::W64);
            let one = self.alu(builder, Alu::Or, &[one, sign]);
            let is_nonnumber = self.is_nonnumber(builder, b);
            let inverse = self.select(builder, is_nonnumber, b, one);
            let inverse = self.select(builder, is_infinite, sign, inverse);
            let inverse = self.select(builder, is_zero, infinity, inverse);
            self.alu(builder, Alu::FMul, &[a, inverse])
        };
        builder.set_exact(before);
        self.select(builder, is_plain, quotient, special)
    }

    /// Whether `value` is neither zero, infinite nor not a number.
    fn is_plain(&self, builder: &mut Builder, value: Value, format: Format) -> Value {
        let size = self.with(builder, Alu::And, value, format.sign() - 1);
        let least = self.with(builder, Alu::ISub, size, 1);
        let end = builder.constant(format.infinity() - 1, format.width);
        self.alu(builder, Alu::ULess, &[least, end])
    }

    fn root_of_double(&self, builder: &mut Builder, alu: Alu, value: Value) -> Value {
        let before = builder.set_exact(true);
        let format = Format::of(Width::W64);
        let (part, exponent) = self.split_exponent(builder, value, format);
        let odd = self.with(builder, Alu::And, exponent, 1);
        let is_odd = self.with(builder, Alu::INotEqual, odd, 0);
        let halved = self.float_with(builder, Alu::FMul, part, 0.5);
        let part = self.select(builder, is_odd, halved, part);
        let exponent = self.alu(builder, Alu::IAdd, &[exponent, odd]);
        let exponent = self.with(builder, Alu::ShiftRightSigned, exponent, 1);
        let single = self.alu_to(builder, Alu::FToF, &[part], Width::W32);
        let guess = self.alu(builder, Alu::FInverseSqrt, &[single]);
        let mut inverse = self.alu_to(builder, Alu::FToF, &[guess], Width::W64);
        let negated = self.alu(builder, Alu::FNeg, &[part]);
        let one = builder.float(1.0, Width::W64);
        for _ in 0..2 {
            let scaled = self.alu(builder, Alu::FMul, &[negated, inverse]);
            let error = self.alu(builder, Alu::Fma, &[scaled, inverse, one]);
            let half = self.float_with(builder, Alu::FMul, inverse, 0.5);
            inverse = self.alu(builder, Alu::Fma, &[half, error, inverse]);
        }
        let (root, exponent, at_zero, at_infinity) = match alu {
            Alu::FSqrt => {
                let root = self.alu(builder, Alu::FMul, &[part, inverse]);
                let negated = self.alu(builder, Alu::FNeg, &[root]);
                let rest = self.alu(builder, Alu::Fma, &[negated, root, part]);
                let half = self.float_with(builder, Alu::FMul, inverse, 0.5);
                let root = self.alu(builder, Alu::Fma, &[rest, half, root]);
                (root, exponent, value, value)
            }
            _ => {
                let exponent = self.alu(builder, Alu::INeg, &[exponent]);
                let sign = self.with(builder, Alu::And, value, format.sign());
                let infinity = self.with(builder, Alu::Or, sign, format.infinity());
                let zero = builder.float(0.0, Width::W64);
                (inverse, exponent, infinity, zero)
            }
        };
        let root = self.load_exponent(builder, root, exponent);
        let is_zero = self.float_with(builder, Alu::FEqual, value, 0.0);
        let is_infinite = self.float_with(builder, Alu::FEqual, value, f64::INFINITY);
        let zero = builder.float(0.0, Width::W64);
        let is_right = self.alu(builder, Alu::FLess, &[zero, value]);
        let not_a_number = builder.constant(format.not_a_number(), Width::W64);
        builder.set_exact(before);
        let root = self.select(builder, is_right, root, not_a_number);
        let root = self.select(builder, is_infinite, at_infinity, root);
        self.select(builder, is_zero, at_zero, root)
    }

    /// `value`, a float, as an integer of `to` by `convert`, which is right for those in range.
    pub(super) fn guarded_whole(
        &self,
        builder: &mut Builder,
        alu: Alu,
        value: Value,
        to: Width,
        convert: impl FnOnce(&mut Builder, Value) -> Value,
    ) -> Value {
        let format = Format::of(builder.width(value));
        let is_signed = alu == Alu::FToS;
        let bits = to.bits() - u32::from(is_signed);
        let end = crate::fold::float_value(
            crate::fold::float_bits(eggos_math::scalbn(1.0, bits as i32), format.width),
            format.width,
        );
        let greatest = to.mask() >> u32::from(is_signed);
        let is_past = match end <= format.most() {
            true => {
                let end = builder.float(end, format.width);
                self.alu(builder, Alu::FLessEqual, &[end, value])
            }
            false => self.float_with(builder, Alu::FEqual, value, f64::INFINITY),
        };
        let least = match is_signed {
            true if end <= format.most() => -end,
            true => f64::NEG_INFINITY,
            false => 0.0,
        };
        let is_before = self.float_with(builder, Alu::FLessEqual, value, least);
        let is_nonnumber = self.is_nonnumber(builder, value);
        let is_outside = self.alu(builder, Alu::Or, &[is_past, is_before]);
        let is_outside = self.alu(builder, Alu::Or, &[is_outside, is_nonnumber]);
        let zero = builder.float(0.0, format.width);
        let kept = self.select(builder, is_outside, zero, value);
        let whole = convert(builder, kept);
        let least = match is_signed {
            true => greatest + 1,
            false => 0,
        };
        let [greatest, least] = [greatest, least].map(|bits| builder.constant(bits, to));
        let whole = self.select(builder, is_before, least, whole);
        self.select(builder, is_past, greatest, whole)
    }

    pub(super) fn convert(
        &self,
        builder: &mut Builder,
        alu: Alu,
        value: Value,
        to: Width,
    ) -> Value {
        let from = builder.width(value);
        match alu {
            Alu::UToU | Alu::SToS => self.resize(builder, alu, value, to),
            Alu::FToF => match (from, to) {
                (Width::W64, _) | (_, Width::W64) if !self.has_doubles() => {
                    self.reformat(builder, value, to)
                }
                (Width::W64, Width::W16) | (Width::W16, Width::W64) => {
                    let single = self.alu_to(builder, alu, &[value], Width::W32);
                    self.alu_to(builder, alu, &[single], to)
                }
                _ => builder.alu_to(alu, &[value], to),
            },
            Alu::FToS | Alu::FToU => self.float_to_whole(builder, alu, value, to),
            _ => self.whole_to_float(builder, alu, value, to),
        }
    }

    fn resize(&self, builder: &mut Builder, alu: Alu, value: Value, to: Width) -> Value {
        let from = builder.width(value);
        match (from, to) {
            _ if from == to => value,
            (Width::Bool, _) => {
                let all = match alu {
                    Alu::SToS => u64::MAX,
                    _ => 1,
                };
                let [all, none] = [all, 0].map(|bits| builder.constant(bits, to));
                self.select(builder, value, all, none)
            }
            (_, Width::Bool) => {
                let lowest = self.with(builder, Alu::And, value, 1);
                self.with(builder, Alu::INotEqual, lowest, 0)
            }
            (Width::W64, _) => {
                let low = builder.alu(Alu::Low, &[value]);
                self.alu_to(builder, alu, &[low], to)
            }
            (_, Width::W64) => {
                let low = self.alu_to(builder, alu, &[value], Width::W32);
                let high = match alu {
                    Alu::SToS => self.with(builder, Alu::ShiftRightSigned, low, 31),
                    _ => builder.integer(0),
                };
                Self::join(builder, low, high)
            }
            _ => builder.alu_to(alu, &[value], to),
        }
    }

    fn float_to_whole(&self, builder: &mut Builder, alu: Alu, value: Value, to: Width) -> Value {
        let from = builder.width(value);
        if from == Width::W16 {
            let single = self.alu_to(builder, Alu::FToF, &[value], Width::W32);
            return self.alu_to(builder, alu, &[single], to);
        }
        let is_direct = from == Width::W32 || self.has_doubles();
        if matches!(to, Width::W8 | Width::W16) {
            let whole = self.alu_to(builder, alu, &[value], Width::W32);
            let kept = match alu {
                Alu::FToS => {
                    let most = to.mask() >> 1;
                    let least = u64::from(!(most as u32));
                    let kept = self.with(builder, Alu::SMin, whole, most);
                    self.with(builder, Alu::SMax, kept, least)
                }
                _ => self.with(builder, Alu::UMin, whole, to.mask()),
            };
            return self.alu_to(builder, Alu::UToU, &[kept], to);
        }
        if to == Width::W32 && is_direct {
            return self.guarded_whole(builder, alu, value, to, |builder, value| {
                builder.alu_to(alu, &[value], to)
            });
        }
        self.guarded_whole(builder, alu, value, to, |builder, value| {
            let size = self.whole_part(builder, value);
            let whole = match alu {
                Alu::FToS => {
                    let format = Format::of(from);
                    let zero = builder.constant(0, from);
                    let sign = self.with(builder, Alu::And, value, format.sign());
                    let is_negative = self.alu(builder, Alu::INotEqual, &[sign, zero]);
                    let negated = self.alu(builder, Alu::INeg, &[size]);
                    self.select(builder, is_negative, negated, size)
                }
                _ => size,
            };
            self.alu_to(builder, Alu::UToU, &[whole], to)
        })
    }

    fn whole_to_float(&self, builder: &mut Builder, alu: Alu, value: Value, to: Width) -> Value {
        let from = builder.width(value);
        let widen = match alu {
            Alu::SToF => Alu::SToS,
            _ => Alu::UToU,
        };
        match from {
            Width::Bool | Width::W8 | Width::W16 => {
                let whole = self.alu_to(builder, widen, &[value], Width::W32);
                return self.alu_to(builder, alu, &[whole], to);
            }
            Width::W32 if to == Width::W32 => return builder.alu_to(alu, &[value], to),
            Width::W32 if to == Width::W16 => {
                let single = self.alu_to(builder, alu, &[value], Width::W32);
                return self.alu_to(builder, Alu::FToF, &[single], to);
            }
            _ => {}
        }
        let wide = self.alu_to(builder, widen, &[value], Width::W64);
        let is_negative = match alu {
            Alu::SToF => {
                let zero = builder.constant(0, Width::W64);
                self.alu(builder, Alu::SLess, &[wide, zero])
            }
            _ => builder.truth(false),
        };
        let negated = self.alu(builder, Alu::INeg, &[wide]);
        let size = self.select(builder, is_negative, negated, wide);
        self.from_whole(builder, is_negative, size, Format::of(to))
    }
}
