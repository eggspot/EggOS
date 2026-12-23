//! Arithmetic, on the scalar unit where all lanes have the same and on the vector unit where
//! they don't.

use super::Generation;
use super::instruction::{Across, AmdInstruction, Details, Operand, SCALAR, VECTOR};
use super::opcodes::Opcode;
use super::select::{Held, Selector, units};
use crate::ir::{Alu, Derivative, Value, Width};
use crate::machine::Register;
use alloc::vec::Vec;

const LANE_IS_ONE: Operand = Operand::small(1);
const ZERO: Operand = Operand::small(0);

/// The scalar comparison for `alu` on arguments of `width`.
pub(super) const fn scalar_test(alu: Alu, width: Width) -> Option<Opcode> {
    Some(match (alu, width) {
        (Alu::IEqual, Width::W64) => Opcode::SCmpEqU64,
        (Alu::INotEqual, Width::W64) => Opcode::SCmpLgU64,
        (Alu::IEqual, Width::W32) => Opcode::SCmpEqU32,
        (Alu::INotEqual, Width::W32) => Opcode::SCmpLgU32,
        (Alu::ULess, Width::W32) => Opcode::SCmpLtU32,
        (Alu::SLess, Width::W32) => Opcode::SCmpLtI32,
        _ => return None,
    })
}

/// The scalar instruction with the same operands that gives `alu`.
const fn plain_scalar(alu: Alu, width: Width) -> Option<Opcode> {
    let is_wide = matches!(width, Width::W64);
    Some(match alu {
        Alu::And if is_wide => Opcode::SAndB64,
        Alu::And => Opcode::SAndB32,
        Alu::Or if is_wide => Opcode::SOrB64,
        Alu::Or => Opcode::SOrB32,
        Alu::Xor if is_wide => Opcode::SXorB64,
        Alu::Xor => Opcode::SXorB32,
        Alu::Not if is_wide => Opcode::SNotB64,
        Alu::Not => Opcode::SNotB32,
        Alu::ShiftLeft if is_wide => Opcode::SLshlB64,
        Alu::ShiftLeft => Opcode::SLshlB32,
        Alu::ShiftRight if is_wide => Opcode::SLshrB64,
        Alu::ShiftRight => Opcode::SLshrB32,
        Alu::ShiftRightSigned if is_wide => Opcode::SAshrI64,
        Alu::ShiftRightSigned => Opcode::SAshrI32,
        Alu::IAdd if !is_wide => Opcode::SAddU32,
        Alu::ISub if !is_wide => Opcode::SSubU32,
        Alu::IMul => Opcode::SMulI32,
        Alu::UMulHigh => Opcode::SMulHiU32,
        Alu::SMulHigh => Opcode::SMulHiI32,
        Alu::UMin => Opcode::SMinU32,
        Alu::UMax => Opcode::SMaxU32,
        Alu::SMin => Opcode::SMinI32,
        Alu::SMax => Opcode::SMaxI32,
        Alu::BitCount => Opcode::SBcnt1I32B32,
        Alu::BitReverse => Opcode::SBrevB32,
        Alu::FindLowest => Opcode::SFf1I32B32,
        _ => return None,
    })
}

/// The vector instruction for floats with the same operands that gives `alu`.
const fn float_opcode(alu: Alu, width: Width) -> Option<Opcode> {
    use Opcode as O;
    let choices = match alu {
        Alu::FAdd => [O::VAddF16, O::VAddF32, O::VAddF64],
        Alu::FMul => [O::VMulF16, O::VMulF32, O::VMulF64],
        Alu::FMulZero => [O::VMulF16, O::VMulLegacyF32, O::VMulF64],
        Alu::Fma => [O::VFmaF16, O::VFmaF32, O::VFmaF64],
        Alu::FMin => [O::VMinF16, O::VMinF32, O::VMinF64],
        Alu::FMax => [O::VMaxF16, O::VMaxF32, O::VMaxF64],
        Alu::FFloor => [O::VFloorF16, O::VFloorF32, O::VFloorF64],
        Alu::FCeil => [O::VCeilF16, O::VCeilF32, O::VCeilF64],
        Alu::FTruncate => [O::VTruncF16, O::VTruncF32, O::VTruncF64],
        Alu::FRoundEven => [O::VRndneF16, O::VRndneF32, O::VRndneF64],
        Alu::FFraction => [O::VFractF16, O::VFractF32, O::VFractF64],
        Alu::FSqrt => [O::VSqrtF16, O::VSqrtF32, O::VSqrtF32],
        Alu::FInverseSqrt => [O::VRsqF16, O::VRsqF32, O::VRsqF32],
        Alu::FReciprocal => [O::VRcpF16, O::VRcpF32, O::VRcpF32],
        Alu::FExp2 => [O::VExpF16, O::VExpF32, O::VExpF32],
        Alu::FLog2 => [O::VLogF16, O::VLogF32, O::VLogF32],
        Alu::FSignificand => [O::VFrexpMantF16, O::VFrexpMantF32, O::VFrexpMantF64],
        Alu::FExponent => [O::VFrexpExpI16F16, O::VFrexpExpI32F32, O::VFrexpExpI32F64],
        _ => return None,
    };
    Some(match width {
        Width::W64 => choices[2],
        Width::W32 => choices[1],
        _ => choices[0],
    })
}

/// The vector instruction for 32-bit integers with the same operands that gives `alu`.
const fn integer_opcode(alu: Alu) -> Option<Opcode> {
    Some(match alu {
        Alu::IAdd => Opcode::VAddNcU32,
        Alu::ISub => Opcode::VSubNcU32,
        Alu::IMul => Opcode::VMulLoU32,
        Alu::UMulHigh => Opcode::VMulHiU32,
        Alu::SMulHigh => Opcode::VMulHiI32,
        Alu::And => Opcode::VAndB32,
        Alu::Or => Opcode::VOrB32,
        Alu::Xor => Opcode::VXorB32,
        Alu::Not => Opcode::VNotB32,
        Alu::UMin => Opcode::VMinU32,
        Alu::UMax => Opcode::VMaxU32,
        Alu::SMin => Opcode::VMinI32,
        Alu::SMax => Opcode::VMaxI32,
        Alu::BitReverse => Opcode::VBfrevB32,
        Alu::FindLowest => Opcode::VFfblB32,
        _ => return None,
    })
}

/// The comparison of vector registers for `alu` on arguments of `width`.
const fn comparison(alu: Alu, width: Width) -> Option<Opcode> {
    use Opcode as O;
    let choices = match alu {
        Alu::FLess => [O::VCmpLtF16, O::VCmpLtF32, O::VCmpLtF64],
        Alu::FLessEqual => [O::VCmpLeF16, O::VCmpLeF32, O::VCmpLeF64],
        Alu::FEqual => [O::VCmpEqF16, O::VCmpEqF32, O::VCmpEqF64],
        Alu::FNotEqual => [O::VCmpNeqF16, O::VCmpNeqF32, O::VCmpNeqF64],
        Alu::ULess => [O::VCmpLtU32, O::VCmpLtU32, O::VCmpLtU64],
        Alu::SLess => [O::VCmpLtI32, O::VCmpLtI32, O::VCmpLtI64],
        Alu::IEqual => [O::VCmpEqU32, O::VCmpEqU32, O::VCmpEqU64],
        Alu::INotEqual => [O::VCmpNeU32, O::VCmpNeU32, O::VCmpNeU64],
        _ => return None,
    };
    Some(match width {
        Width::W64 => choices[2],
        Width::W32 => choices[1],
        _ => choices[0],
    })
}

/// A float's arguments as an instruction reads them.
struct Floats {
    operands: Vec<Operand>,
    details: Details,
}

impl Selector<'_> {
    /// `arguments` for an instruction on floats, their signs changed by the instruction itself.
    fn floats(&mut self, arguments: &[Value]) -> Floats {
        let mut details = Details::NONE;
        let mut operands = Vec::with_capacity(arguments.len());
        for (place, &argument) in arguments.iter().enumerate() {
            let (value, is_negated, is_absolute) = self.peeled(argument);
            details.negated |= u8::from(is_negated) << place;
            details.absolute |= u8::from(is_absolute) << place;
            let is_half = self.width(value) == Width::W16;
            operands.push(self.read_as(value, is_half));
        }
        Floats { operands, details }
    }

    /// The value a float is the negated or positive form of.
    fn peeled(&self, mut value: Value) -> (Value, bool, bool) {
        let (mut is_negated, mut is_absolute) = (false, false);
        while let Some(maker) = self.makers[value.index()] {
            match maker.alu {
                Alu::FNeg => is_negated ^= !is_absolute,
                Alu::FAbs => is_absolute = true,
                _ => break,
            }
            value = maker.arguments.as_slice()[0];
        }
        (value, is_negated, is_absolute)
    }

    /// Computes a float, or something of a float, with one instruction.
    pub(super) fn float(&mut self, result: Value, opcode: Opcode, arguments: &[Value]) {
        let Floats { operands, details } = self.floats(arguments);
        let size = units(self.width(result));
        let register = self.compute(opcode, VECTOR, size, &operands, details);
        self.keep(result, register);
    }

    /// The arguments of the operation that made `value` with `alu`, where nothing else uses it
    /// and it is in vector registers.
    fn within(&self, value: Value, alu: Alu) -> Option<crate::ir::Few> {
        let maker = self.makers[value.index()]?;
        let is_alone = self.uses[value.index()] == 1 && !self.is_scalar[value.index()];
        (maker.alu == alu && is_alone).then_some(maker.arguments)
    }

    pub(super) fn alu(&mut self, result: Value, alu: Alu, arguments: &[Value], is_exact: bool) {
        let from = self.width(match alu {
            Alu::Select => arguments[1],
            _ => arguments[0],
        });
        let to = self.width(result);
        if to == Width::Bool {
            self.truth(result, alu, arguments, from);
        } else if from == Width::Bool {
            self.from_truth(result, alu, arguments[0], to);
        } else if matches!(
            alu,
            Alu::Low | Alu::High | Alu::Join | Alu::UToU | Alu::SToS
        ) {
            self.resize(result, alu, arguments, from, to);
        } else if self.is_scalar[result.index()] {
            self.scalar_alu(result, alu, arguments, from);
        } else {
            self.vector_alu(result, alu, arguments, from, is_exact);
        }
    }

    fn truth(&mut self, result: Value, alu: Alu, arguments: &[Value], from: Width) {
        let is_scalar = self.is_scalar[result.index()];
        if from == Width::Bool {
            let held = match is_scalar {
                true => Held::Scalar(self.combine_words(alu, arguments)),
                false => Held::Mask(self.combine_masks(alu, arguments)),
            };
            self.hold(result, held);
            return;
        }
        if matches!(alu, Alu::UToU | Alu::SToS) {
            let low = self.words(arguments[0])[0];
            if is_scalar {
                let bit = self.scalar(Opcode::SAndB32, 1, &[low, LANE_IS_ONE]);
                self.hold(result, Held::Scalar(bit));
            } else {
                let bit = self.vector(Opcode::VAndB32, 1, &[LANE_IS_ONE, low]);
                let operands = [ZERO, bit.into()];
                let mask = self.compare(Opcode::VCmpNeU32, &operands, Details::NONE);
                self.hold(result, Held::Mask(mask));
            }
            return;
        }
        if is_scalar && let Some(opcode) = scalar_test(alu, from) {
            let operands: Vec<Operand> = arguments
                .iter()
                .map(|&value| self.read_shared(value))
                .collect();
            self.test(opcode, &operands);
            let word = self.chosen(LANE_IS_ONE, ZERO);
            self.hold(result, Held::Scalar(word));
            return;
        }
        let Some(opcode) = comparison(alu, from) else {
            self.unsupported("a comparison");
            return;
        };
        let Floats { operands, details } = match alu {
            Alu::FLess | Alu::FLessEqual | Alu::FEqual | Alu::FNotEqual => self.floats(arguments),
            _ => Floats {
                operands: self.cut(arguments, from, alu == Alu::SLess),
                details: Details::NONE,
            },
        };
        let mask = self.compare(opcode, &operands, details);
        self.hold(result, Held::Mask(mask));
    }

    /// Integers with nothing but themselves in their registers.
    fn cut(&mut self, arguments: &[Value], from: Width, is_signed: bool) -> Vec<Operand> {
        let mut operands = Vec::with_capacity(arguments.len());
        for &argument in arguments {
            let operand = self.read(argument);
            let is_known = self.known[argument.index()].is_some();
            operands.push(match from {
                Width::W8 | Width::W16 if !is_known || is_signed => {
                    self.filled(operand, from, is_signed, VECTOR).into()
                }
                _ => operand,
            });
        }
        operands
    }

    /// The low bits of a word that hold a number of `width`, the rest filled.
    fn filled(&mut self, word: Operand, width: Width, is_signed: bool, file: u8) -> Register {
        let bits = width.bits();
        let is_scalar = file == SCALAR;
        if !is_signed {
            let mask = Operand::Literal(width.mask() as u32);
            let opcode = if is_scalar {
                Opcode::SAndB32
            } else {
                Opcode::VAndB32
            };
            return self.compute(opcode, file, 1, &[mask, word], Details::NONE);
        }
        if is_scalar {
            let opcode = match width {
                Width::W8 => Opcode::SSextI32I8,
                _ => Opcode::SSextI32I16,
            };
            return self.scalar(opcode, 1, &[word]);
        }
        let count = Operand::small(bits as i16);
        self.vector(Opcode::VBfeI32, 1, &[word, ZERO, count])
    }

    fn combine_words(&mut self, alu: Alu, arguments: &[Value]) -> Register {
        let words: Vec<Operand> = arguments
            .iter()
            .map(|&value| self.read_shared(value))
            .collect();
        let mut two = |opcode: Opcode, a: Operand, b: Operand| self.scalar(opcode, 1, &[a, b]);
        match alu {
            Alu::And => two(Opcode::SAndB32, words[0], words[1]),
            Alu::Or => two(Opcode::SOrB32, words[0], words[1]),
            Alu::Not => two(Opcode::SXorB32, words[0], LANE_IS_ONE),
            Alu::IEqual => {
                let differs = two(Opcode::SXorB32, words[0], words[1]);
                two(Opcode::SXorB32, differs.into(), LANE_IS_ONE)
            }
            Alu::Select => {
                self.condition(arguments[0]);
                self.chosen(words[1], words[2])
            }
            _ => two(Opcode::SXorB32, words[0], words[1]),
        }
    }

    fn combine_masks(&mut self, alu: Alu, arguments: &[Value]) -> Register {
        let masks: Vec<Register> = arguments.iter().map(|&value| self.mask(value)).collect();
        let size = self.mask_units();
        let and = self.by_lanes(Opcode::SAndB32, Opcode::SAndB64);
        let and_not = self.by_lanes(Opcode::SAndn2B32, Opcode::SAndn2B64);
        let or = self.by_lanes(Opcode::SOrB32, Opcode::SOrB64);
        let xor = self.by_lanes(Opcode::SXorB32, Opcode::SXorB64);
        let not = self.by_lanes(Opcode::SNotB32, Opcode::SNotB64);
        let mut two = |opcode: Opcode, a: Register, b: Register| {
            self.scalar(opcode, size, &[a.into(), b.into()])
        };
        match alu {
            Alu::And => two(and, masks[0], masks[1]),
            Alu::Or => two(or, masks[0], masks[1]),
            Alu::Not => self.scalar(not, size, &[masks[0].into()]),
            Alu::IEqual => {
                let differs = two(xor, masks[0], masks[1]);
                self.scalar(not, size, &[differs.into()])
            }
            Alu::Select => {
                let when = two(and, masks[1], masks[0]);
                let otherwise = two(and_not, masks[2], masks[0]);
                two(or, when, otherwise)
            }
            _ => two(xor, masks[0], masks[1]),
        }
    }

    /// A truth as a number.
    fn from_truth(&mut self, result: Value, alu: Alu, truth: Value, to: Width) {
        let one = match alu {
            Alu::SToS => Operand::small(-1),
            Alu::UToF | Alu::SToF => {
                let float = crate::fold::float_bits(1.0, to);
                super::select::inline(float, to).unwrap_or(LANE_IS_ONE)
            }
            _ => LANE_IS_ONE,
        };
        let is_scalar = self.is_scalar[result.index()];
        let low = if is_scalar {
            let word = self.read_shared(truth);
            match alu {
                Alu::SToS => self.scalar(Opcode::SSubU32, 1, &[ZERO, word]),
                _ => self.first_lane(word),
            }
        } else {
            let mask = self.mask(truth);
            self.vector(Opcode::VCndmaskB32, 1, &[ZERO, one, mask.into()])
        };
        let register = match (to, alu) {
            (Width::W64, Alu::SToS) => self.join(low.file, &[low.into(), low.into()]),
            (Width::W64, _) => self.join(low.file, &[low.into(), ZERO]),
            _ => low,
        };
        self.keep(result, register);
    }

    /// Integers cut, filled, put together and taken apart.
    fn resize(&mut self, result: Value, alu: Alu, arguments: &[Value], from: Width, to: Width) {
        let is_scalar = self.is_scalar[result.index()];
        let file = if is_scalar { SCALAR } else { VECTOR };
        let words = self.words(arguments[0]);
        let is_signed = alu == Alu::SToS;
        let register = match (alu, from, to) {
            (Alu::Join, Width::W32, _) => {
                let high = self.words(arguments[1])[0];
                self.join(file, &[words[0], high])
            }
            (Alu::Join, ..) => {
                let high = self.words(arguments[1])[0];
                let low = self.filled(words[0], from, false, file);
                let by = Operand::small(from.bits() as i16);
                if is_scalar {
                    let high = self.scalar(Opcode::SLshlB32, 1, &[high, by]);
                    self.scalar(Opcode::SOrB32, 1, &[low.into(), high.into()])
                } else {
                    self.vector(Opcode::VLshlOrB32, 1, &[high, by, low.into()])
                }
            }
            (Alu::High, Width::W64, _) => self.one_word(words[1], file),
            (Alu::High, ..) => {
                let by = Operand::small(to.bits() as i16);
                match is_scalar {
                    true => self.scalar(Opcode::SLshrB32, 1, &[words[0], by]),
                    false => self.vector(Opcode::VLshrrevB32, 1, &[by, words[0]]),
                }
            }
            (Alu::Low, ..) => self.one_word(words[0], file),
            _ if to.bits() <= from.bits() && to != Width::W64 => self.one_word(words[0], file),
            (_, Width::W64, _) => self.join(file, &words),
            _ => {
                let low: Operand = match from {
                    Width::W32 => words[0],
                    _ => self.filled(words[0], from, is_signed, file).into(),
                };
                match (to, is_signed) {
                    (Width::W64, false) => self.join(file, &[low, ZERO]),
                    (Width::W64, true) => {
                        let by = Operand::small(31);
                        let high = match is_scalar {
                            true => self.scalar(Opcode::SAshrI32, 1, &[low, by]),
                            false => self.vector(Opcode::VAshrrevI32, 1, &[by, low]),
                        };
                        self.join(file, &[low, high.into()])
                    }
                    _ => self.one_word(low, file),
                }
            }
        };
        self.keep(result, register);
    }

    fn one_word(&mut self, word: Operand, file: u8) -> Register {
        match word {
            Operand::Register(register) => register,
            _ => self.join(file, &[word]),
        }
    }

    fn scalar_alu(&mut self, result: Value, alu: Alu, arguments: &[Value], from: Width) {
        let size = units(from);
        let is_wide = size == 2;
        if let Some(opcode) = plain_scalar(alu, from) {
            let operands: Vec<Operand> = arguments
                .iter()
                .map(|&value| self.read_shared(value))
                .collect();
            let register = self.scalar(opcode, units(self.width(result)), &operands);
            self.hold(result, Held::Scalar(register));
            return;
        }
        let shared: Vec<Operand> = arguments
            .iter()
            .map(|&value| self.read_shared(value))
            .collect();
        let register = match alu {
            Alu::Select => {
                self.condition(arguments[0]);
                let opcode = match is_wide {
                    true => Opcode::SCselectB64,
                    false => Opcode::SCselectB32,
                };
                self.scalar(opcode, size, &shared[1..])
            }
            Alu::INeg if !is_wide => self.scalar(Opcode::SSubU32, 1, &[ZERO, shared[0]]),
            Alu::IAdd | Alu::ISub | Alu::INeg => {
                let [first, second] = self.halves_of(alu, arguments);
                self.wide_scalar_sum(alu != Alu::IAdd, first, second)
            }
            Alu::FNeg | Alu::FAbs => {
                let words = self.words(arguments[0]);
                let register = self.change_sign(alu, &words, from, SCALAR);
                self.hold(result, Held::Scalar(register));
                return;
            }
            Alu::FindHighest | Alu::FindHighestSigned => {
                let opcode = match alu {
                    Alu::FindHighest => Opcode::SFlbitI32B32,
                    _ => Opcode::SFlbitI32,
                };
                let zeros = self.scalar(opcode, 1, &shared);
                let place = [Operand::small(31), zeros.into()];
                let place = self.scalar(Opcode::SSubU32, 1, &place);
                self.chosen(Operand::small(-1), place.into())
            }
            Alu::ExtractUnsigned | Alu::ExtractSigned => {
                const COUNT_AT: i16 = 16;
                let known = |value: Value| self.known[value.index()];
                let field: Operand = match (known(arguments[1]), known(arguments[2])) {
                    (Some(at), Some(count)) => super::glue::word(at as u32 | (count as u32) << 16),
                    _ => {
                        let count = [shared[2], Operand::small(COUNT_AT)];
                        let count = self.scalar(Opcode::SLshlB32, 1, &count);
                        self.scalar(Opcode::SOrB32, 1, &[count.into(), shared[1]])
                            .into()
                    }
                };
                let opcode = match alu {
                    Alu::ExtractUnsigned => Opcode::SBfeU32,
                    _ => Opcode::SBfeI32,
                };
                self.scalar(opcode, 1, &[shared[0], field])
            }
            _ => {
                self.unsupported("arithmetic on shared values");
                return;
            }
        };
        self.hold(result, Held::Scalar(register));
    }

    /// A float with its sign flipped or cleared, bit by bit.
    fn change_sign(&mut self, alu: Alu, words: &[Operand], width: Width, file: u8) -> Register {
        let sign = match width {
            Width::W16 => 1 << 15,
            _ => 1u32 << 31,
        };
        let is_scalar = file == SCALAR;
        let (opcode, mask) = match (alu, is_scalar) {
            (Alu::FNeg, true) => (Opcode::SXorB32, sign),
            (Alu::FNeg, false) => (Opcode::VXorB32, sign),
            (_, true) => (Opcode::SAndB32, !sign),
            (_, false) => (Opcode::VAndB32, !sign),
        };
        let last = words[words.len() - 1];
        let mask = Operand::Literal(mask);
        let high = self.compute(opcode, file, 1, &[mask, last], Details::NONE);
        match words {
            [low, _] => self.join(file, &[*low, high.into()]),
            _ => high,
        }
    }

    fn vector_alu(
        &mut self,
        result: Value,
        alu: Alu,
        arguments: &[Value],
        from: Width,
        is_exact: bool,
    ) {
        if alu == Alu::FAdd && !is_exact && self.fused(result, arguments, from) {
            return;
        }
        if let Some(opcode) = float_opcode(alu, from) {
            self.float(result, opcode, arguments);
            return;
        }
        let register = match alu {
            Alu::FNeg | Alu::FAbs => {
                let words = self.words(arguments[0]);
                self.change_sign(alu, &words, from, VECTOR)
            }
            Alu::FSaturate => {
                let opcode = match from {
                    Width::W64 => Opcode::VMaxF64,
                    Width::W32 => Opcode::VMaxF32,
                    _ => Opcode::VMaxF16,
                };
                let Floats {
                    mut operands,
                    mut details,
                } = self.floats(arguments);
                operands.push(operands[0]);
                details.negated |= details.negated << 1;
                details.absolute |= details.absolute << 1;
                details.is_clamped = true;
                self.compute(opcode, VECTOR, units(from), &operands, details)
            }
            Alu::FSin | Alu::FCos => {
                let (multiply, opcode) = match (alu, from) {
                    (Alu::FSin, Width::W32) => (Opcode::VMulF32, Opcode::VSinF32),
                    (Alu::FSin, _) => (Opcode::VMulF16, Opcode::VSinF16),
                    (_, Width::W32) => (Opcode::VMulF32, Opcode::VCosF32),
                    _ => (Opcode::VMulF16, Opcode::VCosF16),
                };
                const TURNS_TO_A_RADIAN: Operand = Operand::Code(248);
                let Floats {
                    mut operands,
                    details,
                } = self.floats(arguments);
                operands.push(TURNS_TO_A_RADIAN);
                let turns = self.compute(multiply, VECTOR, 1, &operands, details);
                self.vector(opcode, 1, &[turns.into()])
            }
            Alu::FLoadExponent => {
                let Floats {
                    mut operands,
                    details,
                } = self.floats(&arguments[..1]);
                operands.push(self.read(arguments[1]));
                let opcode = match from {
                    Width::W64 => Opcode::VLdexpF64,
                    _ => Opcode::VLdexpF32,
                };
                self.compute(opcode, VECTOR, units(from), &operands, details)
            }
            Alu::FToF | Alu::FToS | Alu::FToU | Alu::SToF | Alu::UToF => {
                self.convert(result, alu, arguments, from);
                return;
            }
            Alu::Select => {
                let mask = self.mask(arguments[0]);
                let when = self.words(arguments[1]);
                let otherwise = self.words(arguments[2]);
                let words: Vec<Operand> = when
                    .into_iter()
                    .zip(otherwise)
                    .map(|(when, otherwise)| {
                        let operands = [otherwise, when, mask.into()];
                        self.vector(Opcode::VCndmaskB32, 1, &operands).into()
                    })
                    .collect();
                self.together(&words)
            }
            Alu::And | Alu::Or | Alu::Xor | Alu::Not if from == Width::W64 => {
                let opcode = integer_opcode(alu).unwrap_or(Opcode::VAndB32);
                let halves: Vec<Vec<Operand>> =
                    arguments.iter().map(|&value| self.words(value)).collect();
                let words = [0, 1].map(|half| {
                    let operands: Vec<Operand> = halves.iter().map(|words| words[half]).collect();
                    self.vector(opcode, 1, &operands).into()
                });
                self.together(&words)
            }
            Alu::IAdd | Alu::ISub | Alu::INeg if from == Width::W64 => {
                let [first, second] = self.halves_of(alu, arguments);
                self.wide_vector_sum(alu != Alu::IAdd, first, second)
            }
            Alu::INeg => {
                let operand = self.read(arguments[0]);
                self.vector(Opcode::VSubNcU32, 1, &[ZERO, operand])
            }
            Alu::ShiftLeft | Alu::ShiftRight | Alu::ShiftRightSigned => {
                let opcode = match (alu, from) {
                    (Alu::ShiftLeft, Width::W64) => Opcode::VLshlrevB64,
                    (Alu::ShiftLeft, _) => Opcode::VLshlrevB32,
                    (Alu::ShiftRight, Width::W64) => Opcode::VLshrrevB64,
                    (Alu::ShiftRight, _) => Opcode::VLshrrevB32,
                    (_, Width::W64) => Opcode::VAshrrevI64,
                    _ => Opcode::VAshrrevI32,
                };
                let value = self.read(arguments[0]);
                let by = self.read(arguments[1]);
                self.vector(opcode, units(from), &[by, value])
            }
            Alu::BitCount => {
                let value = self.read(arguments[0]);
                self.vector(Opcode::VBcntU32B32, 1, &[value, ZERO])
            }
            Alu::FindHighest | Alu::FindHighestSigned => {
                let opcode = match alu {
                    Alu::FindHighest => Opcode::VFfbhU32,
                    _ => Opcode::VFfbhI32,
                };
                let value = self.read(arguments[0]);
                let zeros = self.vector(opcode, 1, &[value]);
                let place = self.vector_register(1);
                let borrow = self.mask_register();
                self.emit(AmdInstruction {
                    mask: Some(borrow),
                    ..AmdInstruction::new(
                        Opcode::VSubCoU32,
                        Some(place),
                        &[Operand::small(31), zeros.into()],
                    )
                });
                let choices = [place.into(), Operand::small(-1), borrow.into()];
                self.vector(Opcode::VCndmaskB32, 1, &choices)
            }
            Alu::ExtractUnsigned | Alu::ExtractSigned => {
                const ALL: u64 = 32;
                let opcode = match alu {
                    Alu::ExtractUnsigned => Opcode::VBfeU32,
                    _ => Opcode::VBfeI32,
                };
                let operands = [0, 1, 2].map(|place| self.read(arguments[place]));
                let field = self.vector(opcode, 1, &operands);
                match self.known[arguments[2].index()] {
                    Some(ALL) => self.to_vector(operands[0]),
                    Some(_) => field,
                    None => {
                        let all = [Operand::small(ALL as i16), operands[2]];
                        let mask = self.compare(Opcode::VCmpEqU32, &all, Details::NONE);
                        let choices = [field.into(), operands[0], mask.into()];
                        self.vector(Opcode::VCndmaskB32, 1, &choices)
                    }
                }
            }
            Alu::IAdd | Alu::Or if from == Width::W32 => self.sum_of_three(alu, arguments),
            _ => {
                let Some(opcode) = integer_opcode(alu) else {
                    self.unsupported("arithmetic");
                    return;
                };
                let operands: Vec<Operand> =
                    arguments.iter().map(|&value| self.read(value)).collect();
                self.vector(opcode, 1, &operands)
            }
        };
        self.keep(result, register);
    }

    /// One or two words as one register.
    fn together(&mut self, words: &[Operand]) -> Register {
        match words {
            &[Operand::Register(only)] => only,
            _ => self.join(VECTOR, words),
        }
    }

    /// A product and what is added to it in one instruction, where there is a product.
    fn fused(&mut self, result: Value, arguments: &[Value], width: Width) -> bool {
        for (place, &argument) in arguments.iter().enumerate() {
            let (product, is_negated, is_absolute) = self.peeled(argument);
            let is_alone = product == argument || self.uses[argument.index()] == 1;
            if is_absolute || !is_alone {
                continue;
            }
            let Some(factors) = self.within(product, Alu::FMul) else {
                continue;
            };
            if self.makers[product.index()].is_none_or(|maker| maker.is_exact) {
                continue;
            }
            let has_separate_rounding =
                Opcode::VMadF32.number(self.generation()).is_some() && !super::keeps_small(self);
            let opcode = match width {
                Width::W64 => Opcode::VFmaF64,
                Width::W32 if has_separate_rounding => Opcode::VMadF32,
                Width::W32 => Opcode::VFmaF32,
                _ => Opcode::VFmaF16,
            };
            let &[first, second] = factors.as_slice() else {
                continue;
            };
            let Floats {
                operands,
                mut details,
            } = self.floats(&[first, second, arguments[1 - place]]);
            details.negated ^= u8::from(is_negated);
            let register = self.compute(opcode, VECTOR, units(width), &operands, details);
            self.keep(result, register);
            return true;
        }
        false
    }

    /// A sum, or bits put together, with what one of the two was made of taken in as well.
    fn sum_of_three(&mut self, alu: Alu, arguments: &[Value]) -> Register {
        for (place, &argument) in arguments.iter().enumerate() {
            let other = arguments[1 - place];
            let choices: &[(Alu, Opcode)] = match alu {
                Alu::IAdd => &[
                    (Alu::ShiftLeft, Opcode::VLshlAddU32),
                    (Alu::IAdd, Opcode::VAdd3U32),
                ],
                _ => &[
                    (Alu::ShiftLeft, Opcode::VLshlOrB32),
                    (Alu::And, Opcode::VAndOrB32),
                    (Alu::Or, Opcode::VOr3B32),
                ],
            };
            for &(inner, opcode) in choices {
                if let Some(within) = self.within(argument, inner)
                    && let &[first, second] = within.as_slice()
                {
                    let operands = [first, second, other].map(|value| self.read(value));
                    return self.vector(opcode, 1, &operands);
                }
            }
        }
        let opcode = match alu {
            Alu::IAdd => Opcode::VAddNcU32,
            _ => Opcode::VOrB32,
        };
        let operands = [arguments[0], arguments[1]].map(|value| self.read(value));
        self.vector(opcode, 1, &operands)
    }

    /// The halves of the two numbers `alu` adds or takes from each other.
    fn halves_of(&mut self, alu: Alu, arguments: &[Value]) -> [[Operand; 2]; 2] {
        let mut halves = |value: Value| {
            let words = self.words(value);
            [words[0], words[1]]
        };
        match alu {
            Alu::INeg => [[ZERO; 2], halves(arguments[0])],
            _ => [halves(arguments[0]), halves(arguments[1])],
        }
    }

    /// The sum or the difference of two 64-bit numbers all lanes share.
    pub(super) fn wide_scalar_sum(
        &mut self,
        is_difference: bool,
        first: [Operand; 2],
        second: [Operand; 2],
    ) -> Register {
        let opcodes = match is_difference {
            false => [Opcode::SAddU32, Opcode::SAddcU32],
            true => [Opcode::SSubU32, Opcode::SSubbU32],
        };
        let mut pairs = [[first[0], second[0]], [first[1], second[1]]];
        for operand in pairs.as_flattened_mut() {
            if operand.is_vector() || matches!(operand, Operand::Literal(_)) {
                *operand = self.first_lane(*operand).into();
            }
        }
        let low = self.scalar(opcodes[0], 1, &pairs[0]);
        let high = self.scalar(opcodes[1], 1, &pairs[1]);
        self.join(SCALAR, &[low.into(), high.into()])
    }

    /// The same with a number in each lane.
    pub(super) fn wide_vector_sum(
        &mut self,
        is_difference: bool,
        first: [Operand; 2],
        second: [Operand; 2],
    ) -> Register {
        let opcodes = match is_difference {
            false => [Opcode::VAddCoU32, Opcode::VAddcCoU32],
            true => [Opcode::VSubCoU32, Opcode::VSubbCoU32],
        };
        let mut carry: Option<Register> = None;
        let words = [0, 1].map(|half| {
            let mut operands = alloc::vec![first[half], second[half]];
            operands.extend(carry.map(Operand::from));
            let register = self.vector_register(1);
            let mask = self.mask_register();
            self.emit(AmdInstruction {
                mask: Some(mask),
                ..AmdInstruction::new(opcodes[half], Some(register), &operands)
            });
            carry = Some(mask);
            Operand::from(register)
        });
        self.together(&words)
    }

    fn convert(&mut self, result: Value, alu: Alu, arguments: &[Value], from: Width) {
        use Opcode as O;
        let to = self.width(result);
        let opcode = match (alu, from, to) {
            (Alu::FToF, Width::W32, Width::W16) => O::VCvtF16F32,
            (Alu::FToF, Width::W16, _) => O::VCvtF32F16,
            (Alu::FToF, Width::W32, _) => O::VCvtF64F32,
            (Alu::FToF, ..) => O::VCvtF32F64,
            (Alu::FToS, Width::W64, _) => O::VCvtI32F64,
            (Alu::FToS, Width::W32, _) => O::VCvtI32F32,
            (Alu::FToS, ..) => O::VCvtI16F16,
            (Alu::FToU, Width::W64, _) => O::VCvtU32F64,
            (Alu::FToU, Width::W32, _) => O::VCvtU32F32,
            (Alu::FToU, ..) => O::VCvtU16F16,
            (Alu::SToF, _, Width::W64) => O::VCvtF64I32,
            (Alu::SToF, _, Width::W32) => O::VCvtF32I32,
            (Alu::SToF, ..) => O::VCvtF16I16,
            (_, _, Width::W64) => O::VCvtF64U32,
            (_, _, Width::W32) => O::VCvtF32U32,
            _ => O::VCvtF16U16,
        };
        if matches!(alu, Alu::SToF | Alu::UToF) {
            let is_half = from == Width::W16;
            let operand = self.read_as(arguments[0], is_half);
            let register = self.vector(opcode, units(to), &[operand]);
            self.keep(result, register);
            return;
        }
        self.float(result, opcode, arguments);
    }

    /// How much `value` changes from one pixel of a quad to the next.
    pub(super) fn derivative(&mut self, result: Value, derivative: Derivative, value: Value) {
        let (from, to) = match (derivative.vertical, derivative.fine) {
            (false, false) => ([0; 4], [1; 4]),
            (false, true) => ([0, 0, 2, 2], [1, 1, 3, 3]),
            (true, false) => ([0; 4], [2; 4]),
            (true, true) => ([0, 1, 0, 1], [2, 3, 2, 3]),
        };
        let vector = self.read_vector(value);
        let is_half = self.width(value) == Width::W16;
        let take = |lanes: [u16; 4]| Details {
            across: Some(Across::quad(lanes)),
            ..Details::NONE
        };
        let first = self.compute(Opcode::VMovB32, VECTOR, 1, &[vector.into()], take(from));
        let register = if is_half {
            let second = self.compute(Opcode::VMovB32, VECTOR, 1, &[vector.into()], take(to));
            self.vector(Opcode::VSubF16, 1, &[second.into(), first.into()])
        } else {
            let operands = [vector.into(), first.into()];
            self.compute(Opcode::VSubF32, VECTOR, 1, &operands, take(to))
        };
        self.keep(result, register);
    }

    /// Whether the scalar condition holds, as a truth for all lanes.
    pub(super) fn hold_condition(&mut self, result: Value, is_inverted: bool) {
        let (when, otherwise) = match is_inverted {
            true => (ZERO, LANE_IS_ONE),
            false => (LANE_IS_ONE, ZERO),
        };
        let word = self.chosen(when, otherwise);
        let held = match self.is_scalar[result.index()] {
            true => Held::Scalar(word),
            false => {
                let operands = [ZERO, word.into()];
                Held::Mask(self.compare(Opcode::VCmpNeU32, &operands, Details::NONE))
            }
        };
        self.hold(result, held);
    }

    pub(super) fn is_before(&self, generation: Generation) -> bool {
        self.generation() < generation
    }
}
