//! Arithmetic, conversions, matrices, the parts of composites, and the functions of GLSL's
//! extended instruction set.

use super::memory::choose;
use super::module::Instruction;
use super::types::Type;
use super::{Error, Meaning, Translator};
use crate::builder::Builder;
use crate::formulas;
use crate::ir::{Alu, InputPlace, Value, Width};
use alloc::rc::Rc;
use alloc::vec::Vec;

/// An operation computed component by component: what computes it, whether its two arguments
/// change places, and whether the opposite of the answer is meant.
pub(crate) fn simple(opcode: u16) -> Option<(Alu, bool, bool)> {
    let plain = |alu| Some((alu, false, false));
    let swapped = |alu| Some((alu, true, false));
    match opcode {
        126 => plain(Alu::INeg),
        127 => plain(Alu::FNeg),
        128 => plain(Alu::IAdd),
        129 => plain(Alu::FAdd),
        130 => plain(Alu::ISub),
        132 => plain(Alu::IMul),
        133 => plain(Alu::FMul),
        134 => plain(Alu::UDiv),
        135 => plain(Alu::SDiv),
        136 => plain(Alu::FDiv),
        137 => plain(Alu::URem),
        138 => plain(Alu::SRem),
        164 | 170 => plain(Alu::IEqual),
        165 | 171 => plain(Alu::INotEqual),
        166 | 197 => plain(Alu::Or),
        167 | 199 => plain(Alu::And),
        168 | 200 => plain(Alu::Not),
        198 => plain(Alu::Xor),
        172 => swapped(Alu::ULess),
        173 => swapped(Alu::SLess),
        174 => Some((Alu::ULess, false, true)),
        175 => Some((Alu::SLess, false, true)),
        176 => plain(Alu::ULess),
        177 => plain(Alu::SLess),
        178 => Some((Alu::ULess, true, true)),
        179 => Some((Alu::SLess, true, true)),
        180 => plain(Alu::FEqual),
        183 => plain(Alu::FNotEqual),
        184 => plain(Alu::FLess),
        185 => Some((Alu::FLessEqual, true, true)),
        186 => swapped(Alu::FLess),
        187 => Some((Alu::FLessEqual, false, true)),
        188 => plain(Alu::FLessEqual),
        189 => Some((Alu::FLess, true, true)),
        190 => swapped(Alu::FLessEqual),
        191 => Some((Alu::FLess, false, true)),
        204 => plain(Alu::BitReverse),
        4427 => plain(Alu::Fma),
        _ => None,
    }
}

pub(crate) fn conversion(opcode: u16) -> Option<Alu> {
    Some(match opcode {
        109 => Alu::FToU,
        110 => Alu::FToS,
        111 => Alu::SToF,
        112 => Alu::UToF,
        113 | 117 | 120 => Alu::UToU,
        114 => Alu::SToS,
        115 => Alu::FToF,
        _ => return None,
    })
}

/// Whether the arguments of `alu` have to be of one width.
fn is_of_one_width(alu: Alu) -> bool {
    alu.arity() > 1
}

fn as_width(builder: &mut Builder, value: Value, width: Width) -> Value {
    match builder.width(value) == width {
        true => value,
        false => builder.alu_to(Alu::UToU, &[value], width),
    }
}

/// `values`' bits, cut anew into scalars of `width`.
fn recut(builder: &mut Builder, values: &[Value], width: Width) -> Vec<Value> {
    let mut values = values.to_vec();
    while let Some(&first) = values.first() {
        let from = builder.width(first);
        if from == width {
            break;
        }
        values = match from > width {
            true => values
                .iter()
                .flat_map(|&value| [Alu::Low, Alu::High].map(|half| builder.alu(half, &[value])))
                .collect(),
            false => values
                .chunks_exact(2)
                .map(|halves| builder.alu(Alu::Join, halves))
                .collect(),
        };
    }
    values
}

/// Whether one is less than the other: neither is not a number, and they differ.
fn differ(builder: &mut Builder, a: Value, b: Value) -> Value {
    let less = builder.alu(Alu::FLess, &[a, b]);
    let more = builder.alu(Alu::FLess, &[b, a]);
    builder.alu(Alu::Or, &[less, more])
}

/// `value` as precise as a half float; what is too small for a normal one is zero.
fn as_precise_as_half(builder: &mut Builder, value: Value) -> Value {
    let half = builder.alu_to(Alu::FToF, &[value], Width::W16);
    let rounded = builder.alu_to(Alu::FToF, &[half], Width::W32);
    let size = builder.alu(Alu::FAbs, &[rounded]);
    let least = builder.float(1.0 / 16384.0, Width::W32);
    let is_small = builder.alu(Alu::FLess, &[size, least]);
    let zero = builder.float(0.0, Width::W32);
    let zero = formulas::with_sign_of(builder, zero, value);
    builder.select(is_small, zero, rounded)
}

impl Translator<'_> {
    fn arguments(
        &self,
        instruction: &Instruction<'_>,
        from: usize,
    ) -> Result<Vec<Rc<[Value]>>, Error> {
        instruction
            .rest(from)
            .iter()
            .map(|&id| self.values(id))
            .collect()
    }

    /// Computes a result component by component from the arguments', each as long as the first.
    fn each(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        arguments: &[Rc<[Value]>],
        compute: &mut dyn FnMut(&mut Builder, &[Value]) -> Value,
    ) -> Result<(), Error> {
        let count = arguments.first().ok_or(Error::Malformed)?.len();
        if arguments.iter().any(|argument| argument.len() != count) {
            return Err(Error::Malformed);
        }
        let mut values = Vec::with_capacity(count);
        for index in 0..count {
            let own: Vec<Value> = arguments.iter().map(|argument| argument[index]).collect();
            values.push(compute(builder, &own));
        }
        self.result(builder, instruction, values)
    }

    /// The columns and rows of the matrix `id` is.
    fn dimensions(&self, id: u32) -> Result<(usize, usize), Error> {
        match *self.types.get(self.type_of(id)?)? {
            Type::Matrix { column, count } => {
                Ok((count as usize, self.types.parts(column)? as usize))
            }
            _ => Err(Error::Malformed),
        }
    }

    pub(super) fn arithmetic(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let opcode = instruction.opcode;
        if opcode == 169 {
            return self.choose_between(builder, instruction);
        }
        let of = instruction.word(0)?;
        let arguments = match opcode {
            4450..=4455 => Vec::new(),
            _ => self.arguments(instruction, 2)?,
        };
        if arguments.iter().any(|argument| argument.is_empty()) {
            return Err(Error::Malformed);
        }
        if let Some((alu, is_swapped, is_opposite)) = simple(opcode) {
            if arguments.len() != alu.arity() {
                return Err(Error::Malformed);
            }
            let mut is_mixed = false;
            let done = self.each(builder, instruction, &arguments, &mut |builder, values| {
                let first = values[0];
                let width = builder.width(first);
                if is_of_one_width(alu) && values.iter().any(|&value| builder.width(value) != width)
                {
                    is_mixed = true;
                    return first;
                }
                let answer = match is_swapped {
                    true => builder.alu(alu, &[values[1], values[0]]),
                    false => builder.alu(alu, values),
                };
                match is_opposite {
                    true => builder.not(answer),
                    false => answer,
                }
            });
            return match is_mixed {
                true => Err(Error::Malformed),
                false => done,
            };
        }
        if let Some(alu) = conversion(opcode) {
            let width = self.types.width(of)?;
            return self.each(
                builder,
                instruction,
                &arguments,
                &mut |builder, values| match alu == Alu::UToU && builder.width(values[0]) == width {
                    true => values[0],
                    false => builder.alu_to(alu, &[values[0]], width),
                },
            );
        }
        let takes = match opcode {
            156..=160 | 205 | 116 | 124 | 154 | 155 => 1,
            201 => 4,
            202 | 203 => 3,
            _ => 2,
        };
        if !matches!(opcode, 4450..=4455) && arguments.len() < takes {
            return Err(Error::Malformed);
        }
        match opcode {
            131 | 139..=141 | 161..=163 | 181 | 182 => {
                self.each(builder, instruction, &arguments, &mut |builder, values| {
                    let (a, b) = (values[0], values[1]);
                    match opcode {
                        131 => builder.fsub(a, b),
                        139 => formulas::signed_modulo(builder, a, b),
                        140 => formulas::truncated_remainder(builder, a, b),
                        141 => formulas::floor_modulo(builder, a, b),
                        161 | 182 => differ(builder, a, b),
                        181 => {
                            let differ = differ(builder, a, b);
                            builder.not(differ)
                        }
                        _ => {
                            let wrong =
                                [a, b].map(|value| formulas::is_not_a_number(builder, value));
                            let either = builder.alu(Alu::Or, &wrong);
                            match opcode {
                                162 => builder.not(either),
                                _ => either,
                            }
                        }
                    }
                })
            }
            156..=160 => self.each(builder, instruction, &arguments, &mut |builder, values| {
                let value = values[0];
                let width = builder.width(value);
                match opcode {
                    156 => formulas::is_not_a_number(builder, value),
                    157 => formulas::is_infinite(builder, value),
                    158 => {
                        let size = builder.alu(Alu::FAbs, &[value]);
                        let infinity = builder.float(f64::INFINITY, width);
                        builder.alu(Alu::FLess, &[size, infinity])
                    }
                    159 => {
                        let least = match width {
                            Width::W16 => 1.0 / 16384.0,
                            Width::W64 => f64::MIN_POSITIVE,
                            _ => f64::from(f32::MIN_POSITIVE),
                        };
                        let size = builder.alu(Alu::FAbs, &[value]);
                        let infinity = builder.float(f64::INFINITY, width);
                        let least = builder.float(least, width);
                        let is_finite = builder.alu(Alu::FLess, &[size, infinity]);
                        let is_large = builder.alu(Alu::FLessEqual, &[least, size]);
                        builder.alu(Alu::And, &[is_finite, is_large])
                    }
                    _ => {
                        let zero = builder.constant(0, width);
                        builder.alu(Alu::SLess, &[value, zero])
                    }
                }
            }),
            194..=196 => {
                let alu = match opcode {
                    194 => Alu::ShiftRight,
                    195 => Alu::ShiftRightSigned,
                    _ => Alu::ShiftLeft,
                };
                self.each(builder, instruction, &arguments, &mut |builder, values| {
                    let amount = as_width(builder, values[1], Width::W32);
                    builder.alu(alu, &[values[0], amount])
                })
            }
            201 => {
                let [offset, count] = [arguments[2][0], arguments[3][0]]
                    .map(|value| as_width(builder, value, Width::W32));
                self.each(
                    builder,
                    instruction,
                    &arguments[..2],
                    &mut |builder, values| {
                        formulas::insert_bits(builder, values[0], values[1], offset, count)
                    },
                )
            }
            202 | 203 => {
                let [offset, count] = [arguments[1][0], arguments[2][0]]
                    .map(|value| as_width(builder, value, Width::W32));
                let alu = match opcode {
                    202 => Alu::ExtractSigned,
                    _ => Alu::ExtractUnsigned,
                };
                self.each(
                    builder,
                    instruction,
                    &arguments[..1],
                    &mut |builder, values| builder.alu(alu, &[values[0], offset, count]),
                )
            }
            205 => {
                let width = self.types.width(of)?;
                self.each(builder, instruction, &arguments, &mut |builder, values| {
                    let count = builder.alu(Alu::BitCount, &[values[0]]);
                    as_width(builder, count, width)
                })
            }
            116 => self.each(builder, instruction, &arguments, &mut |builder, values| {
                as_precise_as_half(builder, values[0])
            }),
            124 => {
                let width = self.types.width(of)?;
                if width == Width::Bool || builder.width(arguments[0][0]) == Width::Bool {
                    return Err(Error::Malformed);
                }
                let values = recut(builder, &arguments[0], width);
                self.result(builder, instruction, values)
            }
            154 | 155 => {
                let alu = match opcode {
                    154 => Alu::Or,
                    _ => Alu::And,
                };
                let mut whole = arguments[0][0];
                for &value in &arguments[0][1..] {
                    whole = builder.alu(alu, &[whole, value]);
                }
                self.result(builder, instruction, [whole])
            }
            149..=152 => self.wide(builder, instruction, &arguments),
            142..=148 => self.matrix(builder, instruction, &arguments),
            4450..=4455 => self.integer_dot(builder, instruction),
            _ => Err(Error::Unsupported(u32::from(opcode))),
        }
    }

    fn choose_between(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let condition = self.values(instruction.word(2)?)?;
        let first = self.single(instruction.word(2)?)?;
        if builder.width(first) != Width::Bool {
            return Err(Error::Malformed);
        }
        let (yes, no) = (instruction.word(3)?, instruction.word(4)?);
        if let Meaning::Pointer(pointer) = self.meaning(yes)? {
            let pointer = self.into_buffer(builder, pointer.clone())?;
            let other = self.pointer(builder, no)?;
            let other = self.into_buffer(builder, other)?;
            let unsupported = Error::Unsupported(u32::from(instruction.opcode));
            let (Some(a), Some(b)) = (pointer.memory(), other.memory()) else {
                return Err(unsupported);
            };
            if a.space != b.space {
                return Err(unsupported);
            }
            let address = builder.select(first, a.address, b.address);
            let memory = super::Memory {
                address,
                alignment: a.alignment.min(b.alignment),
                ..a.clone()
            };
            let place = super::Place::Memory(memory);
            let chosen = super::Pointer { place, ..pointer };
            return self.mean(instruction.word(1)?, Meaning::Pointer(chosen));
        }
        let (yes, no) = (self.values(yes)?, self.values(no)?);
        if yes.len() != no.len() || condition.len() != 1 && condition.len() != yes.len() {
            return Err(Error::Malformed);
        }
        let mut values = Vec::with_capacity(yes.len());
        for (index, (&a, &b)) in yes.iter().zip(&*no).enumerate() {
            let condition = condition[index.min(condition.len() - 1)];
            if builder.width(a) != builder.width(b) {
                return Err(Error::Malformed);
            }
            values.push(builder.select(condition, a, b));
        }
        self.result(builder, instruction, values)
    }

    /// Operations with a result in two halves: all the lower ones come before the upper ones.
    fn wide(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        arguments: &[Rc<[Value]>],
    ) -> Result<(), Error> {
        let (mut low, mut high) = (Vec::new(), Vec::new());
        for (&a, &b) in arguments[0].iter().zip(&*arguments[1]) {
            let width = builder.width(a);
            if builder.width(b) != width {
                return Err(Error::Malformed);
            }
            let (lower, is_carried) = match instruction.opcode {
                149 => {
                    let sum = builder.iadd(a, b);
                    (sum, Some(builder.alu(Alu::ULess, &[sum, a])))
                }
                150 => {
                    let rest = builder.alu(Alu::ISub, &[a, b]);
                    (rest, Some(builder.alu(Alu::ULess, &[a, b])))
                }
                _ => (builder.alu(Alu::IMul, &[a, b]), None),
            };
            low.push(lower);
            high.push(match (is_carried, instruction.opcode) {
                (Some(is_carried), _) => {
                    let one = builder.constant(1, width);
                    let zero = builder.constant(0, width);
                    builder.select(is_carried, one, zero)
                }
                (None, 151) => builder.alu(Alu::UMulHigh, &[a, b]),
                _ => builder.alu(Alu::SMulHigh, &[a, b]),
            });
        }
        low.extend(high);
        self.result(builder, instruction, low)
    }

    fn matrix(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        arguments: &[Rc<[Value]>],
    ) -> Result<(), Error> {
        let (a, b) = (&*arguments[0], &*arguments[1]);
        let widths = a.iter().chain(b).map(|&value| builder.width(value));
        if a.is_empty()
            || b.is_empty()
            || widths
                .clone()
                .any(|width| Some(width) != widths.clone().next())
        {
            return Err(Error::Malformed);
        }
        let of_columns = |builder: &mut Builder, matrix: &[Value], vector: &[Value]| {
            let rows = matrix.len() / vector.len();
            (0..rows)
                .map(|row| {
                    let across: Vec<Value> =
                        matrix.iter().copied().skip(row).step_by(rows).collect();
                    builder.dot(&across, vector)
                })
                .collect::<Vec<Value>>()
        };
        let values: Vec<Value> = match instruction.opcode {
            142 | 143 => a.iter().map(|&value| builder.fmul(value, b[0])).collect(),
            144 => {
                let (_, rows) = self.dimensions(instruction.word(3)?)?;
                if rows != a.len() {
                    return Err(Error::Malformed);
                }
                b.chunks_exact(rows)
                    .map(|column| builder.dot(a, column))
                    .collect()
            }
            145 => {
                let (columns, _) = self.dimensions(instruction.word(2)?)?;
                if columns != b.len() {
                    return Err(Error::Malformed);
                }
                of_columns(builder, a, b)
            }
            146 => {
                let (columns, _) = self.dimensions(instruction.word(2)?)?;
                let (_, rows) = self.dimensions(instruction.word(3)?)?;
                if columns != rows {
                    return Err(Error::Malformed);
                }
                b.chunks_exact(rows)
                    .flat_map(|column| of_columns(builder, a, column))
                    .collect()
            }
            147 => b
                .iter()
                .flat_map(|&across| {
                    a.iter()
                        .map(|&down| builder.fmul(down, across))
                        .collect::<Vec<Value>>()
                })
                .collect(),
            _ => {
                if a.len() != b.len() {
                    return Err(Error::Malformed);
                }
                alloc::vec![builder.dot(a, b)]
            }
        };
        self.result(builder, instruction, values)
    }

    fn integer_dot(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let opcode = instruction.opcode;
        let is_saturating = opcode >= 4453;
        let (is_a_signed, is_b_signed) = match opcode {
            4450 | 4453 => (true, true),
            4451 | 4454 => (false, false),
            _ => (true, false),
        };
        let is_packed = instruction.operands.len() > 4 + usize::from(is_saturating);
        let result = self.types.width(instruction.word(0)?)?;
        let width = match is_saturating {
            true => Width::W64,
            false => result,
        };
        let mut widened = |builder: &mut Builder, id: u32, is_signed: bool| {
            let mut values = self.values(id)?.to_vec();
            if is_packed {
                let whole = *values.first().ok_or(Error::Malformed)?;
                values = (0..4)
                    .map(|part| formulas::field(builder, whole, 8 * part, 8, is_signed))
                    .collect();
            }
            let alu = match is_signed {
                true => Alu::SToS,
                false => Alu::UToU,
            };
            for value in &mut values {
                if builder.width(*value) != width {
                    *value = builder.alu_to(alu, &[*value], width);
                }
            }
            Ok::<_, Error>(values)
        };
        let a = widened(builder, instruction.word(2)?, is_a_signed)?;
        let b = widened(builder, instruction.word(3)?, is_b_signed)?;
        let mut sum = builder.constant(0, width);
        for (&a, &b) in a.iter().zip(&b) {
            let product = builder.alu(Alu::IMul, &[a, b]);
            sum = builder.iadd(sum, product);
        }
        if is_saturating {
            let more = self.single(instruction.word(4)?)?;
            let largest = result.mask();
            let (alu, low, high) = match is_a_signed {
                true => (Alu::SToS, !(largest >> 1), largest >> 1),
                false => (Alu::UToU, 0, largest),
            };
            if result != Width::W64 {
                let more = builder.alu_to(alu, &[more], Width::W64);
                sum = builder.iadd(sum, more);
                let [low, high] = [low, high].map(|bits| builder.constant(bits, Width::W64));
                let raised = builder.alu(Alu::SMax, &[sum, low]);
                let kept = builder.alu(Alu::SMin, &[raised, high]);
                sum = builder.alu_to(Alu::UToU, &[kept], result);
            } else {
                sum = builder.iadd(sum, more);
            }
        }
        self.result(builder, instruction, [sum])
    }

    pub(super) fn construct(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let mut values = Vec::new();
        for &id in instruction.rest(2) {
            values.extend_from_slice(&self.values(id)?);
        }
        self.result(builder, instruction, values)
    }

    pub(super) fn replicate(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let part = self.values(instruction.word(2)?)?;
        let parts = self.types.parts(instruction.word(0)?)?;
        let values: Vec<Value> = (0..parts).flat_map(|_| part.iter().copied()).collect();
        self.result(builder, instruction, values)
    }

    /// The scalars of `of` that the parts `path` names have, as the first and how many.
    fn part_at(&self, mut of: u32, path: &[u32]) -> Result<(usize, usize), Error> {
        let mut first = 0;
        for &index in path {
            if index >= self.types.parts(of)? {
                return Err(Error::Malformed);
            }
            first += self.types.first_scalar(of, index)?;
            of = self.types.part(of, index)?;
        }
        Ok((first as usize, self.types.count(of)? as usize))
    }

    pub(super) fn composite(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        match instruction.opcode {
            77 => {
                let vector = self.values(instruction.word(2)?)?;
                let index = self.single(instruction.word(3)?)?;
                if vector.is_empty() {
                    return Err(Error::Malformed);
                }
                let chosen = choose(builder, &vector, index);
                self.result(builder, instruction, [chosen])
            }
            78 => {
                let mut vector = self.values(instruction.word(2)?)?.to_vec();
                let new = self.single(instruction.word(3)?)?;
                let index = self.single(instruction.word(4)?)?;
                let width = builder.width(index);
                for (place, value) in (0..).zip(&mut vector) {
                    if builder.width(*value) != builder.width(new) {
                        return Err(Error::Malformed);
                    }
                    let place = builder.constant(place, width);
                    let is_this = builder.alu(Alu::IEqual, &[index, place]);
                    *value = builder.select(is_this, new, *value);
                }
                self.result(builder, instruction, vector)
            }
            79 => {
                let mut both = self.values(instruction.word(2)?)?.to_vec();
                both.extend_from_slice(&self.values(instruction.word(3)?)?);
                let width = self.types.width(instruction.word(0)?)?;
                let mut values = Vec::new();
                for &index in instruction.rest(4) {
                    values.push(match index {
                        u32::MAX => builder.undefined(width),
                        _ => *both.get(index as usize).ok_or(Error::Malformed)?,
                    });
                }
                self.result(builder, instruction, values)
            }
            80 => self.construct(builder, instruction),
            4463 => self.replicate(builder, instruction),
            81 => {
                let whole = instruction.word(2)?;
                let (first, count) = self.part_at(self.type_of(whole)?, instruction.rest(3))?;
                let values = self.values(whole)?;
                self.result(builder, instruction, &values[first..first + count])
            }
            82 => {
                let part = self.values(instruction.word(2)?)?;
                let whole = instruction.word(3)?;
                let (first, count) = self.part_at(self.type_of(whole)?, instruction.rest(4))?;
                if part.len() != count {
                    return Err(Error::Malformed);
                }
                let mut values = self.values(whole)?.to_vec();
                values[first..first + count].copy_from_slice(&part);
                self.result(builder, instruction, values)
            }
            83 => {
                let meaning = self.meaning(instruction.word(2)?)?.clone();
                self.mean(instruction.word(1)?, meaning)
            }
            84 => {
                let matrix = instruction.word(2)?;
                let (_, rows) = self.dimensions(matrix)?;
                let values = self.values(matrix)?;
                let turned: Vec<Value> = (0..rows)
                    .flat_map(|row| values.iter().copied().skip(row).step_by(rows))
                    .collect();
                self.result(builder, instruction, turned)
            }
            _ => {
                let values = self.values(instruction.word(2)?)?;
                self.result(builder, instruction, values)
            }
        }
    }

    pub(super) fn extended(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let set = self
            .module
            .extended_sets
            .get(&instruction.word(2)?)
            .ok_or(Error::Malformed)?;
        if !set {
            return Ok(());
        }
        let number = instruction.word(3)?;
        let takes = match number {
            43..=46 | 49 | 50 | 70 | 72 | 81 => 3,
            25 | 26 | 35 | 37..=42 | 48 | 51 | 53 | 67 | 68 | 71 | 77..=80 => 2,
            _ => 1,
        };
        if instruction.rest(4).len() < takes {
            return Err(Error::Malformed);
        }
        if matches!(number, 76..=78) {
            let input = match number {
                76 => InputPlace::Centroid,
                77 => InputPlace::Sample(self.single(instruction.word(5)?)?),
                _ => {
                    let offset = self.values(instruction.word(5)?)?;
                    let &[x, y] = &*offset else {
                        return Err(Error::Malformed);
                    };
                    InputPlace::Offset(x, y)
                }
            };
            let values = self.interpolate(builder, instruction.word(4)?, input)?;
            return self.result(builder, instruction, values);
        }
        if matches!(number, 35 | 36 | 51 | 52) {
            return self.split(builder, instruction, number);
        }
        let arguments = self.arguments(instruction, 4)?;
        let is_uneven = arguments.iter().any(|argument| argument.is_empty())
            || !matches!(number, 33 | 34 | 72)
                && arguments
                    .iter()
                    .any(|argument| argument.len() != arguments[0].len());
        if is_uneven {
            return Err(Error::Malformed);
        }
        if let Some(values) = self.on_vectors(builder, instruction, number, &arguments)? {
            return self.result(builder, instruction, values);
        }
        let mut is_known = true;
        self.each(builder, instruction, &arguments, &mut |builder, values| {
            on_scalars(builder, number, values).unwrap_or_else(|| {
                is_known = false;
                values[0]
            })
        })?;
        match is_known {
            true => Ok(()),
            false => Err(Error::Unsupported(number)),
        }
    }

    /// The functions that split a float in two: one part goes through a pointer, or both come
    /// back.
    fn split(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        number: u32,
    ) -> Result<(), Error> {
        let (mut first, mut second) = (Vec::new(), Vec::new());
        for &value in &*self.values(instruction.word(4)?)? {
            if number < 37 {
                let whole = builder.alu(Alu::FTruncate, &[value]);
                let rest = builder.fsub(value, whole);
                first.push(formulas::with_sign_of(builder, rest, value));
                second.push(whole);
            } else {
                first.push(builder.alu(Alu::FSignificand, &[value]));
                second.push(builder.alu(Alu::FExponent, &[value]));
            }
        }
        if matches!(number, 35 | 51) {
            let pointer = self.pointer(builder, instruction.word(5)?)?;
            self.assign(builder, pointer, &second)?;
        } else {
            first.extend(second);
        }
        self.result(builder, instruction, first)
    }

    fn on_vectors(
        &self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
        number: u32,
        arguments: &[Rc<[Value]>],
    ) -> Result<Option<Vec<Value>>, Error> {
        let first = &*arguments[0];
        let one = |value: Value| Ok(Some(alloc::vec![value]));
        match number {
            33 | 34 => {
                let (columns, rows) = self.dimensions(instruction.word(4)?)?;
                if columns != rows {
                    return Err(Error::Malformed);
                }
                match number {
                    33 => one(formulas::determinant(builder, first, columns)),
                    _ => Ok(Some(formulas::inverse(builder, first, columns))),
                }
            }
            54..=57 => {
                let (bits, is_signed) = match number {
                    54 => (8, true),
                    55 => (8, false),
                    56 => (16, true),
                    _ => (16, false),
                };
                let parts: Vec<Value> = first
                    .iter()
                    .map(|&value| formulas::to_normalised(builder, value, bits, is_signed))
                    .collect();
                one(formulas::pack(builder, &parts, bits))
            }
            58 => {
                let parts: Vec<Value> = first
                    .iter()
                    .map(|&value| formulas::to_half_bits(builder, value))
                    .collect();
                one(formulas::pack(builder, &parts, 16))
            }
            59 | 65 => {
                let width = match number {
                    59 => Width::W64,
                    _ => Width::W32,
                };
                Ok(Some(recut(builder, first, width)))
            }
            60 | 61 | 63 | 64 => {
                let (bits, count, is_signed) = match number {
                    60 => (16, 2, true),
                    61 => (16, 2, false),
                    63 => (8, 4, true),
                    _ => (8, 4, false),
                };
                Ok(Some(
                    (0..count)
                        .map(|part| {
                            let at = part * bits;
                            formulas::from_normalised(builder, first[0], at, bits, is_signed)
                        })
                        .collect(),
                ))
            }
            62 => Ok(Some(
                [0, 16]
                    .map(|at| formulas::from_half_bits(builder, first[0], at))
                    .to_vec(),
            )),
            66 => one(formulas::length(builder, first)),
            67 => {
                let apart: Vec<Value> = first
                    .iter()
                    .zip(&*arguments[1])
                    .map(|(&a, &b)| builder.fsub(a, b))
                    .collect();
                one(formulas::length(builder, &apart))
            }
            68 => {
                let (&[ax, ay, az], &[bx, by, bz]) = (first, &*arguments[1]) else {
                    return Err(Error::Malformed);
                };
                let product = formulas::cross(builder, [ax, ay, az], [bx, by, bz]);
                Ok(Some(product.to_vec()))
            }
            69 => Ok(Some(formulas::normalise(builder, first))),
            70 => {
                let facing = builder.dot(&arguments[2], &arguments[1]);
                let zero = builder.float(0.0, builder.width(facing));
                let is_facing = builder.alu(Alu::FLess, &[facing, zero]);
                Ok(Some(
                    first
                        .iter()
                        .map(|&value| {
                            let turned = builder.alu(Alu::FNeg, &[value]);
                            builder.select(is_facing, value, turned)
                        })
                        .collect(),
                ))
            }
            71 => Ok(Some(formulas::reflect(builder, first, &arguments[1]))),
            72 => {
                if first.len() != arguments[1].len() {
                    return Err(Error::Malformed);
                }
                let mut eta = arguments[2][0];
                let width = builder.width(first[0]);
                if builder.width(eta) != width {
                    eta = builder.alu_to(Alu::FToF, &[eta], width);
                }
                let bent = formulas::refract(builder, first, &arguments[1], eta);
                Ok(Some(bent))
            }
            _ => Ok(None),
        }
    }
}

/// The function of GLSL's set that is one operation of ours.
pub(crate) fn plain_function(number: u32) -> Option<Alu> {
    Some(match number {
        1 | 2 => Alu::FRoundEven,
        3 => Alu::FTruncate,
        4 => Alu::FAbs,
        8 => Alu::FFloor,
        9 => Alu::FCeil,
        10 => Alu::FFraction,
        13 => Alu::FSin,
        14 => Alu::FCos,
        29 => Alu::FExp2,
        30 => Alu::FLog2,
        31 => Alu::FSqrt,
        32 => Alu::FInverseSqrt,
        37 | 79 => Alu::FMin,
        38 => Alu::UMin,
        39 => Alu::SMin,
        40 | 80 => Alu::FMax,
        41 => Alu::UMax,
        42 => Alu::SMax,
        50 => Alu::Fma,
        73 => Alu::FindLowest,
        74 => Alu::FindHighestSigned,
        75 => Alu::FindHighest,
        _ => return None,
    })
}

/// The functions of GLSL's set that work on each component alone.
fn on_scalars(builder: &mut Builder, number: u32, values: &[Value]) -> Option<Value> {
    let x = values[0];
    let width = builder.width(x);
    let Some(alu) = plain_function(number) else {
        return on_scalars_by_formula(builder, number, values, width);
    };
    let has_one_width = values.iter().all(|&value| builder.width(value) == width);
    (has_one_width && values.len() == alu.arity()).then(|| builder.alu(alu, values))
}

fn on_scalars_by_formula(
    builder: &mut Builder,
    number: u32,
    values: &[Value],
    width: Width,
) -> Option<Value> {
    let x = values[0];
    let mut scaled = |factor: f64| {
        let factor = builder.float(factor, width);
        builder.fmul(x, factor)
    };
    match (number, values) {
        (11, _) => return Some(scaled(core::f64::consts::PI / 180.0)),
        (12, _) => return Some(scaled(180.0 / core::f64::consts::PI)),
        _ => {}
    }
    Some(match (number, values) {
        (5, _) => formulas::iabs(builder, x),
        (6, _) => formulas::fsign(builder, x),
        (7, _) => formulas::isign(builder, x),
        (15, _) => formulas::tan(builder, x),
        (16, _) => formulas::asin(builder, x),
        (17, _) => formulas::acos(builder, x),
        (18, _) => formulas::atan(builder, x),
        (19, _) => formulas::sinh(builder, x),
        (20, _) => formulas::cosh(builder, x),
        (21, _) => formulas::tanh(builder, x),
        (22, _) => formulas::asinh(builder, x),
        (23, _) => formulas::acosh(builder, x),
        (24, _) => formulas::atanh(builder, x),
        (25, &[y, x]) => formulas::atan2(builder, y, x),
        (26, &[x, y]) => formulas::pow(builder, x, y),
        (27, _) => formulas::exp(builder, x),
        (28, _) => formulas::log(builder, x),
        (43 | 81, &[x, low, high]) => builder.fclamp(x, low, high),
        (44, &[x, low, high]) => {
            let raised = builder.alu(Alu::UMax, &[x, low]);
            builder.alu(Alu::UMin, &[raised, high])
        }
        (45, &[x, low, high]) => {
            let raised = builder.alu(Alu::SMax, &[x, low]);
            builder.alu(Alu::SMin, &[raised, high])
        }
        (46, &[a, b, t]) => formulas::mix(builder, a, b, t),
        (48, &[edge, x]) => formulas::step(builder, edge, x),
        (49, &[low, high, x]) => formulas::smooth_step(builder, low, high, x),
        (53, &[x, exponent]) => {
            let exponent = match builder.width(exponent) {
                Width::W32 => exponent,
                _ => builder.alu_to(Alu::SToS, &[exponent], Width::W32),
            };
            builder.alu(Alu::FLoadExponent, &[x, exponent])
        }
        _ => return None,
    })
}
