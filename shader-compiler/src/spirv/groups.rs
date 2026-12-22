//! Barriers and what the invocations of a subgroup compute from each other's values.

use super::memory::{ordered_by, scope_of};
use super::module::Instruction;
use super::{Error, Translator};
use crate::builder::Builder;
use crate::ir::{Alu, Combine, Kind, Ordered, Scope, SubgroupOperation, SystemValue, Value, Width};
use alloc::vec::Vec;

/// The bits of word `word` of a 128-bit mask whose places are below `count`.
fn below(builder: &mut Builder, count: Value, word: u32) -> Value {
    let [first, zero, whole, one] = [32 * word, 0, 32, 1].map(|number| builder.integer(number));
    let further = builder.alu(Alu::ISub, &[count, first]);
    let left = builder.alu(Alu::SMax, &[further, zero]);
    let is_full = builder.alu(Alu::ULess, &[left, whole]);
    let power = builder.alu(Alu::ShiftLeft, &[one, left]);
    let some = builder.alu(Alu::ISub, &[power, one]);
    let all = builder.integer(u32::MAX);
    builder.select(is_full, some, all)
}

/// The words of a built-in mask of the subgroup's invocations: those equal to this one, not
/// before it, after it, not after it or before it, by their built-ins' order.
pub(super) fn mask(builder: &mut Builder, which: u32) -> Vec<Value> {
    let own = builder.system(SystemValue::SubgroupInvocation);
    let size = builder.system(SystemValue::SubgroupSize);
    let next = builder.iadd_constant(own, 1);
    (0..4)
        .map(|word| {
            let before = below(builder, own, word);
            let up_to = below(builder, next, word);
            let mut rest = |from: Value| {
                let all = below(builder, size, word);
                let others = builder.not(from);
                builder.alu(Alu::And, &[all, others])
            };
            match which {
                0 => {
                    let others = builder.not(before);
                    builder.alu(Alu::And, &[up_to, others])
                }
                1 => rest(before),
                2 => rest(up_to),
                3 => up_to,
                _ => before,
            }
        })
        .collect()
}

fn ask(
    builder: &mut Builder,
    operation: SubgroupOperation,
    value: Value,
    index: Option<Value>,
) -> Value {
    let width = match operation {
        SubgroupOperation::AllEqual => Width::Bool,
        _ => builder.width(value),
    };
    let kind = Kind::Subgroup {
        operation,
        value: Some(value),
        index,
        cluster: 0,
    };
    builder.one(kind, width)
}

fn combine_of(opcode: u16) -> Combine {
    match opcode {
        349 => Combine::IAdd,
        350 => Combine::FAdd,
        351 => Combine::IMul,
        352 => Combine::FMul,
        353 => Combine::SMin,
        354 => Combine::UMin,
        355 => Combine::FMin,
        356 => Combine::SMax,
        357 => Combine::UMax,
        358 => Combine::FMax,
        359 | 362 => Combine::And,
        360 | 363 => Combine::Or,
        _ => Combine::Xor,
    }
}

impl Translator<'_> {
    pub(super) fn group(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let opcode = instruction.opcode;
        if matches!(opcode, 224 | 225) {
            return self.barrier(builder, instruction);
        }
        let first = match opcode {
            4421 | 4422 | 4428..=4430 | 4432 | 5110 | 5111 => 2,
            _ => 3,
        };
        let argument = |index: usize| self.values(instruction.word(first + index)?);
        let number = |builder: &mut Builder, index: usize| -> Result<Value, Error> {
            let value = *argument(index)?.first().ok_or(Error::Malformed)?;
            Ok(match builder.width(value) {
                Width::W32 => value,
                _ => builder.alu_to(Alu::UToU, &[value], Width::W32),
            })
        };
        let ballot = || match argument(0)? {
            words if words.len() == 4 => Ok(words),
            _ => Err(Error::Malformed),
        };
        let values: Vec<Value> = match opcode {
            333 => alloc::vec![builder.one(
                Kind::Subgroup {
                    operation: SubgroupOperation::Elect,
                    value: None,
                    index: None,
                    cluster: 0,
                },
                Width::Bool,
            )],
            334 | 335 | 4428 | 4429 => {
                let operation = match opcode {
                    334 | 4428 => SubgroupOperation::All,
                    _ => SubgroupOperation::Any,
                };
                let value = *argument(0)?.first().ok_or(Error::Malformed)?;
                alloc::vec![ask(builder, operation, value, None)]
            }
            336 | 4430 => {
                let mut all = builder.truth(true);
                for &value in &*argument(0)? {
                    let equal = ask(builder, SubgroupOperation::AllEqual, value, None);
                    all = builder.alu(Alu::And, &[all, equal]);
                }
                alloc::vec![all]
            }
            338 | 4422 => argument(0)?
                .iter()
                .map(|&value| ask(builder, SubgroupOperation::BroadcastFirst, value, None))
                .collect(),
            337 | 345 | 346 | 347 | 348 | 4431 | 4432 | 365 => {
                let index = number(builder, 1)?;
                let own = match opcode {
                    346..=348 | 4431 => builder.system(SystemValue::SubgroupInvocation),
                    _ => index,
                };
                let index = match opcode {
                    346 => builder.alu(Alu::Xor, &[own, index]),
                    347 => builder.alu(Alu::ISub, &[own, index]),
                    348 => builder.iadd(own, index),
                    4431 => {
                        let size = match instruction.operands.get(first + 2) {
                            Some(_) => number(builder, 2)?,
                            None => builder.system(SystemValue::SubgroupSize),
                        };
                        let one = builder.integer(1);
                        let places = builder.alu(Alu::ISub, &[size, one]);
                        let others = builder.not(places);
                        let cluster = builder.alu(Alu::And, &[own, others]);
                        let moved = builder.iadd(own, index);
                        let place = builder.alu(Alu::And, &[moved, places]);
                        builder.alu(Alu::Or, &[cluster, place])
                    }
                    _ => index,
                };
                let operation = match opcode {
                    365 => SubgroupOperation::QuadRead,
                    _ => SubgroupOperation::Read,
                };
                argument(0)?
                    .iter()
                    .map(|&value| ask(builder, operation, value, Some(index)))
                    .collect()
            }
            339 | 4421 => {
                let kind = Kind::Subgroup {
                    operation: SubgroupOperation::Ballot,
                    value: argument(0)?.first().copied(),
                    index: None,
                    cluster: 0,
                };
                builder.several(kind, Width::W32, 4)
            }
            340 | 341 => {
                let words = ballot()?;
                let place = match opcode {
                    340 => builder.system(SystemValue::SubgroupInvocation),
                    _ => number(builder, 1)?,
                };
                let [five, one] = [5, 1].map(|number| builder.integer(number));
                let word = builder.alu(Alu::ShiftRight, &[place, five]);
                let word = super::memory::choose(builder, &words, word);
                let moved = builder.alu(Alu::ShiftRight, &[word, place]);
                let bit = builder.alu(Alu::And, &[moved, one]);
                alloc::vec![builder.is_nonzero(bit)]
            }
            342 => {
                let words = self.values(instruction.word(first + 1)?)?;
                if words.len() != 4 {
                    return Err(Error::Malformed);
                }
                let own = builder.system(SystemValue::SubgroupInvocation);
                let end = match instruction.word(first)? {
                    0 => builder.system(SystemValue::SubgroupSize),
                    1 => builder.iadd_constant(own, 1),
                    _ => own,
                };
                let mut count = builder.integer(0);
                for (word, &bits) in (0..).zip(&*words) {
                    let counted = below(builder, end, word);
                    let bits = builder.alu(Alu::And, &[bits, counted]);
                    let more = builder.alu(Alu::BitCount, &[bits]);
                    count = builder.iadd(count, more);
                }
                alloc::vec![count]
            }
            343 | 344 => {
                let words = ballot()?;
                let size = builder.system(SystemValue::SubgroupSize);
                let mut found = builder.integer(u32::MAX);
                let order = [0, 1, 2, 3].map(|word: u32| match opcode {
                    343 => 3 - word,
                    _ => word,
                });
                for word in order {
                    let active = below(builder, size, word);
                    let bits = builder.alu(Alu::And, &[words[word as usize], active]);
                    let alu = match opcode {
                        343 => Alu::FindLowest,
                        _ => Alu::FindHighest,
                    };
                    let place = builder.alu(alu, &[bits]);
                    let place = builder.iadd_constant(place, 32 * word);
                    let is_here = builder.is_nonzero(bits);
                    found = builder.select(is_here, place, found);
                }
                alloc::vec![found]
            }
            349..=364 => {
                let combine = combine_of(opcode);
                let (operation, cluster) = match instruction.word(first)? {
                    0 => (SubgroupOperation::Reduce(combine), 0),
                    1 => (SubgroupOperation::InclusiveScan(combine), 0),
                    2 => (SubgroupOperation::ExclusiveScan(combine), 0),
                    3 => {
                        let size = self.known(builder, instruction.word(first + 2)?)?;
                        (SubgroupOperation::Reduce(combine), size)
                    }
                    _ => return Err(Error::Unsupported(u32::from(opcode))),
                };
                let given = self.values(instruction.word(first + 1)?)?;
                given
                    .iter()
                    .map(|&value| {
                        let kind = Kind::Subgroup {
                            operation,
                            value: Some(value),
                            index: None,
                            cluster,
                        };
                        builder.one(kind, builder.width(value))
                    })
                    .collect()
            }
            366 => {
                let operation = match self.known(builder, instruction.word(first + 1)?)? {
                    0 => SubgroupOperation::QuadSwapHorizontal,
                    1 => SubgroupOperation::QuadSwapVertical,
                    _ => SubgroupOperation::QuadSwapDiagonal,
                };
                argument(0)?
                    .iter()
                    .map(|&value| ask(builder, operation, value, None))
                    .collect()
            }
            5110 | 5111 => {
                let own = *argument(0)?.first().ok_or(Error::Malformed)?;
                let alu = match opcode {
                    5110 => Alu::And,
                    _ => Alu::Or,
                };
                let swaps = [
                    SubgroupOperation::QuadSwapHorizontal,
                    SubgroupOperation::QuadSwapVertical,
                    SubgroupOperation::QuadSwapDiagonal,
                ];
                let mut whole = own;
                for swap in swaps {
                    let other = ask(builder, swap, own, None);
                    whole = builder.alu(alu, &[whole, other]);
                }
                alloc::vec![whole]
            }
            _ => return Err(Error::Unsupported(u32::from(opcode))),
        };
        self.result(builder, instruction, values)
    }

    fn barrier(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let (execution, rest) = match instruction.opcode {
            224 => {
                let scope = self.known(builder, instruction.word(0)?)?;
                (Some(scope_of(scope)), instruction.rest(1))
            }
            _ => (None, instruction.rest(0)),
        };
        let &[memory, semantics] = rest else {
            return Err(Error::Malformed);
        };
        let ordered = ordered_by(self.known(builder, semantics)?);
        let memory = match ordered == Ordered::default() {
            true => Scope::Invocation,
            false => scope_of(self.known(builder, memory)?),
        };
        builder.effect(Kind::Barrier {
            execution,
            memory,
            ordered,
        });
        Ok(())
    }
}
