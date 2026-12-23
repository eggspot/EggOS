//! What the invocations of a wave compute from each other's values.

use super::Dxil;
use crate::bitcode::lower::{Call, Error, Lower};
use crate::builder::Builder;
use crate::ir::{Alu, Combine, Kind, SubgroupOperation, SystemValue, Value, Width};
use alloc::vec::Vec;

fn ask(
    builder: &mut Builder,
    operation: SubgroupOperation,
    value: Option<Value>,
    index: Option<Value>,
) -> Value {
    let width = match (operation, value) {
        (SubgroupOperation::AllEqual, _) | (_, None) => Width::Bool,
        (_, Some(value)) => builder.width(value),
    };
    let kind = Kind::Subgroup {
        operation,
        value,
        index,
        cluster: 0,
    };
    builder.one(kind, width)
}

/// How operation `number` combines numbers.
fn combine_of(number: u32, is_unsigned: bool, is_float: bool) -> Option<Combine> {
    Some(match (number, is_float, is_unsigned) {
        (0, true, _) => Combine::FAdd,
        (0, false, _) => Combine::IAdd,
        (1, true, _) => Combine::FMul,
        (1, false, _) => Combine::IMul,
        (2, true, _) => Combine::FMin,
        (2, false, true) => Combine::UMin,
        (2, false, false) => Combine::SMin,
        (3, true, _) => Combine::FMax,
        (3, false, true) => Combine::UMax,
        (3, false, false) => Combine::SMax,
        _ => return None,
    })
}

fn combine_bits(number: u32) -> Option<Combine> {
    Some(match number {
        0 => Combine::And,
        1 => Combine::Or,
        2 => Combine::Xor,
        _ => return None,
    })
}

/// A bit for each lane where `condition` is true.
fn ballot(builder: &mut Builder, condition: Value) -> Vec<Value> {
    let kind = Kind::Subgroup {
        operation: SubgroupOperation::Ballot,
        value: Some(condition),
        index: None,
        cluster: 0,
    };
    builder.several(kind, Width::W32, 4)
}

/// Runs `work` once for the lanes of each group with equal `keys`, a group after another; what
/// it gives.
fn by_group(
    builder: &mut Builder,
    keys: &[Value],
    work: &mut dyn FnMut(&mut Builder) -> Vec<Value>,
) -> Vec<Value> {
    let zero = builder.integer(0);
    let out = builder.begin_block();
    let (again, _) = builder.begin_loop(Vec::new());
    let mut is_equal = builder.truth(true);
    for &key in keys {
        let first = ask(builder, SubgroupOperation::BroadcastFirst, Some(key), None);
        let is_same = builder.alu(Alu::IEqual, &[key, first]);
        is_equal = builder.alu(Alu::And, &[is_equal, is_same]);
    }
    builder.begin_if(is_equal);
    let given = work(builder);
    let locals: Vec<_> = given
        .iter()
        .map(|&value| {
            let local = builder.local(builder.width(value), 1);
            builder.write_local(local, zero, value);
            local
        })
        .collect();
    builder.branch(out, Vec::new());
    builder.end();
    builder.branch(again, Vec::new());
    builder.end();
    builder.effect(Kind::Unreachable);
    builder.end();
    locals
        .into_iter()
        .map(|local| builder.read_local(local, zero))
        .collect()
}

impl Lower<'_, Dxil<'_>> {
    pub(super) fn wave(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Vec<Value>, Error> {
        use SubgroupOperation as Operation;
        match operation {
            110 => return Ok(alloc::vec![ask(builder, Operation::Elect, None, None)]),
            111 => return Ok(alloc::vec![builder.system(SystemValue::SubgroupInvocation)]),
            112 => return Ok(alloc::vec![builder.system(SystemValue::SubgroupSize)]),
            _ => {}
        }
        let values = self.values(builder, Self::argument(call, 1)?)?;
        let is_float = call.parameters.get(1).is_some_and(|&of| self.is_float(of));
        let &first = values.first().ok_or(Error::Malformed)?;
        let each = |builder: &mut Builder, operation: Operation, index: Option<Value>| {
            values
                .iter()
                .map(|&value| ask(builder, operation, Some(value), index))
                .collect::<Vec<Value>>()
        };
        let counted = |builder: &mut Builder| {
            let [one, zero] = [1, 0].map(|number| builder.integer(number));
            builder.select(first, one, zero)
        };
        let combined = |lower: &Self| {
            let is_unsigned = lower.fixed(call, 3)? != 0;
            combine_of(lower.fixed(call, 2)?, is_unsigned, is_float).ok_or(Error::Malformed)
        };
        Ok(match operation {
            113 => each(builder, Operation::Any, None),
            114 => each(builder, Operation::All, None),
            115 => each(builder, Operation::AllEqual, None),
            116 => ballot(builder, first),
            117 => {
                let lane = self.integer(builder, call, 2)?;
                each(builder, Operation::Read, Some(lane))
            }
            118 => each(builder, Operation::BroadcastFirst, None),
            119 => each(builder, Operation::Reduce(combined(self)?), None),
            120 => {
                let combine = combine_bits(self.fixed(call, 2)?).ok_or(Error::Malformed)?;
                each(builder, Operation::Reduce(combine), None)
            }
            121 => each(builder, Operation::ExclusiveScan(combined(self)?), None),
            122 => {
                let lane = self.integer(builder, call, 2)?;
                each(builder, Operation::QuadRead, Some(lane))
            }
            123 => {
                let swap = match self.fixed(call, 2)? {
                    0 => Operation::QuadSwapHorizontal,
                    1 => Operation::QuadSwapVertical,
                    _ => Operation::QuadSwapDiagonal,
                };
                each(builder, swap, None)
            }
            135 | 136 => {
                let one = counted(builder);
                let operation = match operation {
                    135 => Operation::Reduce(Combine::IAdd),
                    _ => Operation::ExclusiveScan(Combine::IAdd),
                };
                alloc::vec![ask(builder, operation, Some(one), None)]
            }
            165 => by_group(builder, &values, &mut |builder| {
                let yes = builder.truth(true);
                ballot(builder, yes)
            }),
            166 | 167 => {
                let keys: Vec<Value> = (2..6)
                    .map(|index| self.scalar(builder, call, index))
                    .collect::<Result<_, _>>()?;
                let (combine, given) = match operation {
                    167 => (Combine::IAdd, alloc::vec![counted(builder)]),
                    _ => {
                        let combine = match self.fixed(call, 6)? {
                            0 => combine_of(0, false, is_float),
                            4 => combine_of(1, false, is_float),
                            bits => combine_bits(bits - 1),
                        };
                        (combine.ok_or(Error::Malformed)?, values.to_vec())
                    }
                };
                by_group(builder, &keys, &mut |builder| {
                    given
                        .iter()
                        .map(|&value| {
                            let scan = Operation::ExclusiveScan(combine);
                            ask(builder, scan, Some(value), None)
                        })
                        .collect()
                })
            }
            _ => {
                let alu = match self.fixed(call, 2)? {
                    0 => Alu::Or,
                    _ => Alu::And,
                };
                let mut whole = first;
                for swap in [
                    Operation::QuadSwapHorizontal,
                    Operation::QuadSwapVertical,
                    Operation::QuadSwapDiagonal,
                ] {
                    let other = ask(builder, swap, Some(first), None);
                    whole = builder.alu(alu, &[whole, other]);
                }
                alloc::vec![whole]
            }
        })
    }
}
