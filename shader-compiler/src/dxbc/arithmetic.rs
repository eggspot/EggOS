//! Arithmetic, conversions, derivatives and inputs taken elsewhere in the pixel.

use super::operand::as_mask;
use super::tokens::{Instruction, Operand};
use super::{Error, Translator, spread};
use crate::builder::Builder;
use crate::formulas::{from_half_bits, insert_bits, to_half_bits};
use crate::ir::{Alu, Derivative, InputPlace, Kind, Value, Width};
use alloc::vec::Vec;

/// What a component of a result is computed from, and how.
#[derive(Debug, Clone, Copy)]
enum Plan {
    /// Floats, with an operation on them.
    Float(Alu),
    Integer(Alu),
    /// Compared: whether the arguments change places, and whether the answer is turned round.
    Compare {
        alu: Alu,
        is_float: bool,
        is_swapped: bool,
        is_negated: bool,
    },
    /// Of another type: from a float or not.
    Convert {
        alu: Alu,
        from_float: bool,
    },
}

const fn compare(alu: Alu, is_float: bool, is_swapped: bool, is_negated: bool) -> Plan {
    Plan::Compare {
        alu,
        is_float,
        is_swapped,
        is_negated,
    }
}

fn plan(opcode: u32) -> Option<Plan> {
    Some(match opcode {
        0 => Plan::Float(Alu::FAdd),
        14 => Plan::Float(Alu::FDiv),
        25 => Plan::Float(Alu::FExp2),
        26 => Plan::Float(Alu::FFraction),
        47 => Plan::Float(Alu::FLog2),
        51 => Plan::Float(Alu::FMin),
        52 => Plan::Float(Alu::FMax),
        56 => Plan::Float(Alu::FMul),
        64 => Plan::Float(Alu::FRoundEven),
        65 => Plan::Float(Alu::FFloor),
        66 => Plan::Float(Alu::FCeil),
        67 => Plan::Float(Alu::FTruncate),
        68 => Plan::Float(Alu::FInverseSqrt),
        75 => Plan::Float(Alu::FSqrt),
        129 => Plan::Float(Alu::FReciprocal),
        1 => Plan::Integer(Alu::And),
        30 => Plan::Integer(Alu::IAdd),
        36 => Plan::Integer(Alu::SMax),
        37 => Plan::Integer(Alu::SMin),
        40 => Plan::Integer(Alu::INeg),
        41 => Plan::Integer(Alu::ShiftLeft),
        42 => Plan::Integer(Alu::ShiftRightSigned),
        59 => Plan::Integer(Alu::Not),
        60 => Plan::Integer(Alu::Or),
        83 => Plan::Integer(Alu::UMax),
        84 => Plan::Integer(Alu::UMin),
        85 => Plan::Integer(Alu::ShiftRight),
        87 => Plan::Integer(Alu::Xor),
        134 => Plan::Integer(Alu::BitCount),
        136 => Plan::Integer(Alu::FindLowest),
        141 => Plan::Integer(Alu::BitReverse),
        24 => compare(Alu::FEqual, true, false, false),
        29 => compare(Alu::FLessEqual, true, true, false),
        49 => compare(Alu::FLess, true, false, false),
        57 => compare(Alu::FNotEqual, true, false, false),
        32 => compare(Alu::IEqual, false, false, false),
        33 => compare(Alu::SLess, false, false, true),
        34 => compare(Alu::SLess, false, false, false),
        39 => compare(Alu::INotEqual, false, false, false),
        79 => compare(Alu::ULess, false, false, false),
        80 => compare(Alu::ULess, false, false, true),
        27 => Plan::Convert {
            alu: Alu::FToS,
            from_float: true,
        },
        28 => Plan::Convert {
            alu: Alu::FToU,
            from_float: true,
        },
        43 => Plan::Convert {
            alu: Alu::SToF,
            from_float: false,
        },
        86 => Plan::Convert {
            alu: Alu::UToF,
            from_float: false,
        },
        _ => return None,
    })
}

/// Each argument's value for one component after another.
fn columns(arguments: &[Vec<Value>]) -> impl Iterator<Item = Vec<Value>> + '_ {
    let count = arguments.first().map_or(0, Vec::len);
    (0..count).map(move |place| arguments.iter().map(|values| values[place]).collect())
}

impl Translator<'_> {
    pub(super) fn arithmetic(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let operands = instruction.operands()?;
        let (to, from) = operands.split_first().ok_or(Error::Malformed)?;
        let places = to.written();
        if let Some(plan) = plan(instruction.opcode) {
            let mut values = self.planned(builder, plan, from, &places)?;
            if matches!(plan, Plan::Float(_)) {
                saturate(builder, instruction, &mut values);
            }
            return self.write(builder, to, &values);
        }
        let from_at = |index: usize| from.get(index).ok_or(Error::Malformed);
        match instruction.opcode {
            15..=17 => {
                let count = instruction.opcode as u8 - 13;
                let along: Vec<u8> = (0..count).collect();
                let a = self.floats(builder, from_at(0)?, &along)?;
                let b = self.floats(builder, from_at(1)?, &along)?;
                let mut value = [builder.dot(&a, &b)];
                saturate(builder, instruction, &mut value);
                self.write(builder, to, &spread(&value, places.len()))
            }
            50 => {
                let a = self.floats(builder, from_at(0)?, &places)?;
                let b = self.floats(builder, from_at(1)?, &places)?;
                let c = self.floats(builder, from_at(2)?, &places)?;
                let mut values: Vec<Value> = columns(&[a, b, c])
                    .map(|part| {
                        let product = builder.fmul(part[0], part[1]);
                        builder.fadd(product, part[2])
                    })
                    .collect();
                saturate(builder, instruction, &mut values);
                self.write(builder, to, &values)
            }
            35 | 82 => {
                let a = self.integers(builder, from_at(0)?, &places)?;
                let b = self.integers(builder, from_at(1)?, &places)?;
                let c = self.integers(builder, from_at(2)?, &places)?;
                let values: Vec<Value> = columns(&[a, b, c])
                    .map(|part| {
                        let product = builder.alu(Alu::IMul, &part[..2]);
                        builder.iadd(product, part[2])
                    })
                    .collect();
                self.write(builder, to, &values)
            }
            54 => {
                let mut values = self.floats(builder, from_at(0)?, &places)?;
                saturate(builder, instruction, &mut values);
                self.write(builder, to, &values)
            }
            55 => {
                let conditions = self.read(builder, from_at(0)?, &places)?;
                let a = self.floats(builder, from_at(1)?, &places)?;
                let b = self.floats(builder, from_at(2)?, &places)?;
                let mut values: Vec<Value> = columns(&[conditions, a, b])
                    .map(|part| {
                        let is_true = builder.is_nonzero(part[0]);
                        builder.select(is_true, part[1], part[2])
                    })
                    .collect();
                saturate(builder, instruction, &mut values);
                self.write(builder, to, &values)
            }
            38 | 77 | 78 | 81 | 132 | 133 | 142 => self.pair(builder, instruction, &operands),
            11 | 12 | 122..=125 => {
                let direction = Derivative {
                    vertical: matches!(instruction.opcode, 12 | 124 | 125),
                    fine: matches!(instruction.opcode, 123 | 125),
                };
                let mut values = self.floats(builder, from_at(0)?, &places)?;
                for value in &mut values {
                    *value = builder.one(Kind::Derivative(direction, *value), Width::W32);
                }
                saturate(builder, instruction, &mut values);
                self.write(builder, to, &values)
            }
            130 | 131 => {
                let is_to_half = instruction.opcode == 130;
                let mut values = match is_to_half {
                    true => self.floats(builder, from_at(0)?, &places)?,
                    false => self.integers(builder, from_at(0)?, &places)?,
                };
                for value in &mut values {
                    *value = match is_to_half {
                        true => to_half_bits(builder, *value),
                        false => from_half_bits(builder, *value, 0),
                    };
                }
                self.write(builder, to, &values)
            }
            135 | 137 => {
                let alu = match instruction.opcode {
                    135 => Alu::FindHighest,
                    _ => Alu::FindHighestSigned,
                };
                let mut values = self.integers(builder, from_at(0)?, &places)?;
                for value in &mut values {
                    *value = from_the_top(builder, alu, *value);
                }
                self.write(builder, to, &values)
            }
            138..=140 | 213 => {
                let arguments = (0..operands.len() - 1)
                    .map(|index| self.integers(builder, from_at(index)?, &places))
                    .collect::<Result<Vec<_>, _>>()?;
                if arguments.len() < 3 + usize::from(instruction.opcode == 140) {
                    return Err(Error::Malformed);
                }
                let values: Vec<Value> = columns(&arguments)
                    .map(|part| bit_field(builder, instruction.opcode, &part))
                    .collect();
                self.write(builder, to, &values)
            }
            191..=202 | 210..=212 | 214..=217 => self.double(builder, instruction, to, from),
            203..=205 => {
                let at = match instruction.opcode {
                    203 => {
                        let steps = self.integers(builder, from_at(1)?, &[0, 1])?;
                        let [x, y] = [steps[0], steps[1]].map(|step| {
                            let [first, bits] = [0, 4].map(|number| builder.integer(number));
                            let step = builder.alu(Alu::ExtractSigned, &[step, first, bits]);
                            let step = builder.alu_to(Alu::SToF, &[step], Width::W32);
                            let sixteenth = builder.float(1.0 / 16.0, Width::W32);
                            builder.fmul(step, sixteenth)
                        });
                        InputPlace::Offset(x, y)
                    }
                    204 => InputPlace::Sample(self.integers(builder, from_at(1)?, &[0])?[0]),
                    _ => InputPlace::Centroid,
                };
                let values = self.read_input_at(builder, from_at(0)?, &places, at)?;
                self.write(builder, to, &values)
            }
            other => Err(Error::Unsupported(other)),
        }
    }

    fn planned(
        &mut self,
        builder: &mut Builder,
        plan: Plan,
        from: &[Operand],
        places: &[u8],
    ) -> Result<Vec<Value>, Error> {
        let (alu, is_float) = match plan {
            Plan::Float(alu) => (alu, true),
            Plan::Integer(alu) => (alu, false),
            Plan::Compare { alu, is_float, .. } => (alu, is_float),
            Plan::Convert { alu, from_float } => (alu, from_float),
        };
        if from.len() < alu.arity() {
            return Err(Error::Malformed);
        }
        let mut arguments = from[..alu.arity()]
            .iter()
            .map(|operand| match is_float {
                true => self.floats(builder, operand, places),
                false => self.integers(builder, operand, places),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Plan::Compare {
            is_swapped: true, ..
        } = plan
        {
            arguments.reverse();
        }
        Ok(columns(&arguments)
            .map(|part| {
                let value = builder.alu_to(
                    alu,
                    &part,
                    match alu.is_comparison() {
                        true => Width::Bool,
                        false => Width::W32,
                    },
                );
                match plan {
                    Plan::Compare { is_negated, .. } => {
                        let is_true = match is_negated {
                            true => builder.not(value),
                            false => value,
                        };
                        as_mask(builder, is_true)
                    }
                    _ => value,
                }
            })
            .collect())
    }

    /// The instructions with two results.
    fn pair(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        operands: &[Operand],
    ) -> Result<(), Error> {
        let [first, second, from @ ..] = operands else {
            return Err(Error::Malformed);
        };
        let from_at = |index: usize| from.get(index).ok_or(Error::Malformed);
        let mut results = [Vec::new(), Vec::new()];
        for (to, result, is_second) in [(first, 0, false), (second, 1, true)] {
            let places = to.written();
            let values: Vec<Value> = match instruction.opcode {
                77 => {
                    let alu = match is_second {
                        true => Alu::FCos,
                        false => Alu::FSin,
                    };
                    let mut values = self.floats(builder, from_at(0)?, &places)?;
                    for value in &mut values {
                        *value = builder.alu(alu, &[*value]);
                    }
                    saturate(builder, instruction, &mut values);
                    values
                }
                142 => {
                    let conditions = self.read(builder, from_at(0)?, &places)?;
                    let a = self.floats(builder, from_at(1)?, &places)?;
                    let b = self.floats(builder, from_at(2)?, &places)?;
                    columns(&[conditions, a, b])
                        .map(|part| {
                            let is_true = builder.is_nonzero(part[0]);
                            match is_second {
                                true => builder.select(is_true, part[1], part[2]),
                                false => builder.select(is_true, part[2], part[1]),
                            }
                        })
                        .collect()
                }
                opcode => {
                    let a = self.integers(builder, from_at(0)?, &places)?;
                    let b = self.integers(builder, from_at(1)?, &places)?;
                    columns(&[a, b])
                        .map(|part| integer_pair(builder, opcode, is_second, &part))
                        .collect()
                }
            };
            results[result] = values;
        }
        self.write(builder, first, &results[0])?;
        self.write(builder, second, &results[1])
    }

    fn double(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        to: &Operand,
        from: &[Operand],
    ) -> Result<(), Error> {
        let opcode = instruction.opcode;
        let from_at = |index: usize| from.get(index).ok_or(Error::Malformed);
        let places = to.written();
        let single_pairs: Vec<u8> = (0..places.len().min(2) as u8).collect();
        match opcode {
            195..=198 => {
                let a = self.doubles(builder, from_at(0)?, &single_pairs)?;
                let b = self.doubles(builder, from_at(1)?, &single_pairs)?;
                let values: Vec<Value> = columns(&[a, b])
                    .map(|part| {
                        let is_true = match opcode {
                            195 => builder.alu(Alu::FEqual, &part),
                            196 => builder.alu(Alu::FLessEqual, &[part[1], part[0]]),
                            197 => builder.alu(Alu::FLess, &part),
                            _ => builder.alu(Alu::FNotEqual, &part),
                        };
                        as_mask(builder, is_true)
                    })
                    .collect();
                return self.write(builder, to, &spread(&values, places.len()));
            }
            201 | 214 | 215 => {
                let alu = match opcode {
                    201 => Alu::FToF,
                    214 => Alu::FToS,
                    _ => Alu::FToU,
                };
                let mut values = self.doubles(builder, from_at(0)?, &single_pairs)?;
                for value in &mut values {
                    *value = builder.alu_to(alu, &[*value], Width::W32);
                }
                if opcode == 201 {
                    saturate(builder, instruction, &mut values);
                }
                return self.write(builder, to, &spread(&values, places.len()));
            }
            _ => {}
        }
        let pairs: Vec<u8> = [0, 1]
            .into_iter()
            .filter(|pair| places.contains(&(2 * pair)))
            .collect();
        let mut values = match opcode {
            202 | 216 | 217 => {
                let first: Vec<u8> = (0..pairs.len() as u8).collect();
                let (alu, given) = match opcode {
                    202 => (Alu::FToF, self.floats(builder, from_at(0)?, &first)?),
                    216 => (Alu::SToF, self.integers(builder, from_at(0)?, &first)?),
                    _ => (Alu::UToF, self.integers(builder, from_at(0)?, &first)?),
                };
                given
                    .into_iter()
                    .map(|value| builder.alu_to(alu, &[value], Width::W64))
                    .collect()
            }
            200 => {
                let conditions = self.read(builder, from_at(0)?, &pairs)?;
                let a = self.doubles(builder, from_at(1)?, &pairs)?;
                let b = self.doubles(builder, from_at(2)?, &pairs)?;
                columns(&[conditions, a, b])
                    .map(|part| {
                        let is_true = builder.is_nonzero(part[0]);
                        builder.select(is_true, part[1], part[2])
                    })
                    .collect()
            }
            199 => self.doubles(builder, from_at(0)?, &pairs)?,
            _ => {
                let alu = match opcode {
                    191 => Alu::FAdd,
                    192 => Alu::FMax,
                    193 => Alu::FMin,
                    194 => Alu::FMul,
                    210 => Alu::FDiv,
                    211 => Alu::Fma,
                    _ => Alu::FReciprocal,
                };
                let arguments = (0..alu.arity())
                    .map(|index| self.doubles(builder, from_at(index)?, &pairs))
                    .collect::<Result<Vec<_>, _>>()?;
                columns(&arguments)
                    .map(|part| builder.alu(alu, &part))
                    .collect::<Vec<Value>>()
            }
        };
        saturate(builder, instruction, &mut values);
        self.write_doubles(builder, to, &values)
    }
}

fn saturate(builder: &mut Builder, instruction: &Instruction<'_>, values: &mut [Value]) {
    if instruction.saturates() {
        for value in values {
            *value = builder.alu(Alu::FSaturate, &[*value]);
        }
    }
}

/// How many bits are above the one `alu` finds, or all ones when there is none.
pub(crate) fn from_the_top(builder: &mut Builder, alu: Alu, value: Value) -> Value {
    let place = builder.alu(alu, &[value]);
    let highest = builder.width(value).bits() - 1;
    let [none, top] = [u32::MAX, highest].map(|bits| builder.integer(bits));
    let is_none = builder.alu(Alu::IEqual, &[place, none]);
    let above = builder.alu(Alu::ISub, &[top, place]);
    builder.select(is_none, none, above)
}

/// One component of an instruction about some bits of a value.
fn bit_field(builder: &mut Builder, opcode: u32, part: &[Value]) -> Value {
    if opcode == 213 {
        return masked_differences(builder, part[0], part[1], part[2]);
    }
    let low = builder.integer(31);
    let [count, offset] = [part[0], part[1]].map(|value| builder.alu(Alu::And, &[value, low]));
    match opcode {
        138 => builder.alu(Alu::ExtractUnsigned, &[part[2], offset, count]),
        139 => builder.alu(Alu::ExtractSigned, &[part[2], offset, count]),
        _ => insert_bits(builder, part[3], part[2], offset, count),
    }
}

/// `sum` and the differences of the bytes of `reference` and `source`, but for the bytes that
/// are zero in `reference`.
pub(crate) fn masked_differences(
    builder: &mut Builder,
    reference: Value,
    source: Value,
    mut sum: Value,
) -> Value {
    for byte in 0..4 {
        let [a, b] = [reference, source]
            .map(|value| crate::formulas::field(builder, value, 8 * byte, 8, false));
        let difference = builder.alu(Alu::ISub, &[a, b]);
        let size = crate::formulas::iabs(builder, difference);
        let counts = builder.is_nonzero(a);
        let zero = builder.integer(0);
        let size = builder.select(counts, size, zero);
        sum = builder.iadd(sum, size);
    }
    sum
}

/// One component of the first or the second result of an integer instruction with two.
fn integer_pair(builder: &mut Builder, opcode: u32, is_second: bool, part: &[Value]) -> Value {
    let alu = match (opcode, is_second) {
        (38, false) => Alu::SMulHigh,
        (81, false) => Alu::UMulHigh,
        (38 | 81, true) => Alu::IMul,
        (78, false) => Alu::UDiv,
        (78, true) => Alu::URem,
        (132, false) => Alu::IAdd,
        (_, false) => Alu::ISub,
        (132, true) => {
            let sum = builder.iadd(part[0], part[1]);
            let carries = builder.alu(Alu::ULess, &[sum, part[0]]);
            let [one, zero] = [1, 0].map(|bits| builder.integer(bits));
            return builder.select(carries, one, zero);
        }
        (_, true) => {
            let borrows = builder.alu(Alu::ULess, part);
            let [one, zero] = [1, 0].map(|bits| builder.integer(bits));
            return builder.select(borrows, one, zero);
        }
    };
    builder.alu(alu, part)
}
