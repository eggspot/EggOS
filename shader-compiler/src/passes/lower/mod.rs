//! Writes what a GPU lacks with what it has: wide and narrow integers, doubles, division, loads
//! its memory instructions can't do, inputs indexed while the shader runs. A back end says what
//! it has with a [`Machine`] and meets nothing else afterwards.

mod doubles;
mod floats;
mod integers;
mod memory;

#[cfg(test)]
mod tests;

use super::rewrite::{Rewriter, rewrite};
use crate::builder::Builder;
use crate::ir::{
    Alu, AtomicOperation, Few, ImageQuery, Kind, Level, Sample, SampleKind, Shader, Slot, Space,
    SubgroupOperation, SystemValue, Value, Varying, Width,
};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// How well a GPU computes something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ability {
    /// It doesn't.
    No,
    /// As the form says, except for arguments instruction sets leave open: a zero divisor, the
    /// one signed quotient that doesn't fit, a shift or a bit field past the end, and a float no
    /// integer of the result's width is near.
    InRange,
    /// As the form says.
    Yes,
}

/// The whole texels a sample can move its place by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offsets {
    pub least: i32,
    pub greatest: i32,
    /// Whether they may be computed by the shader.
    pub computed: bool,
}

/// What a GPU has.
pub trait Machine {
    /// How well it computes `alu` for arguments of `from` and a result of `to`; `from` is the
    /// width of what [`Alu::Select`] chooses from. [`Alu::Join`], [`Alu::Low`] and [`Alu::High`]
    /// are never asked about.
    fn computes(&self, alu: Alu, from: Width, to: Width) -> Ability;

    /// Whether it reads and writes values of `width` in `space` at any address that is a
    /// multiple of `alignment` bytes.
    fn reaches(&self, space: &Space, width: Width, alignment: u32) -> bool;

    /// Whether it does `operation` on `width` in `space` at once; it always has
    /// [`AtomicOperation::CompareExchange`], and the bitwise ones for 32 bits.
    fn combines(&self, _space: &Space, _operation: AtomicOperation, _width: Width) -> bool {
        true
    }

    /// Whether an input or output slot can be chosen while the shader runs.
    fn indexes_slots(&self) -> bool {
        false
    }

    /// Whether [`SubgroupOperation::QuadRead`] takes an index that isn't a constant.
    fn reads_any_of_a_quad(&self) -> bool {
        false
    }

    /// The offsets a sample of this kind takes.
    fn offsets(&self, _kind: SampleKind) -> Offsets {
        Offsets {
            least: -8,
            greatest: 7,
            computed: false,
        }
    }
}

/// Leaves only what `machine` has in `shader`.
pub fn lower(shader: &mut Shader, machine: &dyn Machine) {
    rewrite(shader, &mut Lowerer { machine });
}

struct Lowerer<'a> {
    machine: &'a dyn Machine,
}

/// The value of `known`'s bits as a signed 32-bit number, when it is known.
fn known_signed(builder: &Builder, value: Value) -> Option<i32> {
    let bits = builder.known(value)?;
    i32::try_from(crate::fold::signed_value(bits, builder.width(value))).ok()
}

/// How many slots an access to `slot` and `component` may reach, by its declaration.
fn reach(declared: &[Varying], slot: Slot, component: u8) -> u32 {
    declared
        .iter()
        .filter(|varying| varying.slot == slot && varying.components >> component & 1 != 0)
        .map(|varying| u32::from(varying.slots))
        .max()
        .unwrap_or(1)
        .max(1)
}

impl Lowerer<'_> {
    /// `alu` of `arguments`, with a result of `to`, written with what the machine has.
    fn alu_to(&self, builder: &mut Builder, alu: Alu, arguments: &[Value], to: Width) -> Value {
        let is_known = arguments
            .iter()
            .all(|&argument| builder.known(argument).is_some());
        if is_known || matches!(alu, Alu::Join | Alu::Low | Alu::High) {
            return builder.alu_to(alu, arguments, to);
        }
        let from = match alu {
            Alu::Select => builder.width(arguments[1]),
            _ => builder.width(arguments[0]),
        };
        match self.machine.computes(alu, from, to) {
            Ability::Yes => builder.alu_to(alu, arguments, to),
            Ability::InRange => self.in_range(builder, alu, arguments, to),
            Ability::No => self.written_out(builder, alu, arguments, to),
        }
    }

    /// The same with the result's usual width.
    fn alu(&self, builder: &mut Builder, alu: Alu, arguments: &[Value]) -> Value {
        let to = builder.natural_width(alu, arguments);
        self.alu_to(builder, alu, arguments, to)
    }

    fn select(&self, builder: &mut Builder, condition: Value, yes: Value, no: Value) -> Value {
        self.alu(builder, Alu::Select, &[condition, yes, no])
    }

    /// `alu` of `value` and a constant of the same width.
    fn with(&self, builder: &mut Builder, alu: Alu, value: Value, bits: u64) -> Value {
        let constant = builder.constant(bits, builder.width(value));
        self.alu(builder, alu, &[value, constant])
    }

    /// Keeps the arguments of an operation the machine has to those it is sure about.
    fn in_range(&self, builder: &mut Builder, alu: Alu, arguments: &[Value], to: Width) -> Value {
        match alu {
            Alu::UDiv | Alu::URem | Alu::SDiv | Alu::SRem => {
                self.guarded_division(builder, alu, arguments[0], arguments[1])
            }
            Alu::ShiftLeft | Alu::ShiftRight | Alu::ShiftRightSigned => {
                let bits = builder.width(arguments[0]).bits();
                let amount = self.shift_amount(builder, arguments[1], bits);
                builder.alu(alu, &[arguments[0], amount])
            }
            Alu::ExtractUnsigned | Alu::ExtractSigned => {
                let bits = builder.width(arguments[0]).bits();
                let (at, count) = self.field_within(builder, arguments[1], arguments[2], bits);
                builder.alu(alu, &[arguments[0], at, count])
            }
            Alu::FToS | Alu::FToU => {
                self.guarded_whole(builder, alu, arguments[0], to, |builder, value| {
                    builder.alu_to(alu, &[value], to)
                })
            }
            _ => self.written_out(builder, alu, arguments, to),
        }
    }

    fn written_out(
        &self,
        builder: &mut Builder,
        alu: Alu,
        arguments: &[Value],
        to: Width,
    ) -> Value {
        match alu {
            Alu::FToF | Alu::FToS | Alu::FToU | Alu::SToF | Alu::UToF | Alu::UToU | Alu::SToS => {
                self.convert(builder, alu, arguments[0], to)
            }
            _ if alu.is_float() => self.float(builder, alu, arguments, to),
            _ => self.integer(builder, alu, arguments, to),
        }
    }

    /// The input or output of the slot `index` after `slot`, asked for one slot at a time.
    fn chosen_slot(
        &self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let (slot, component, index, is_output) = match *kind {
            Kind::ReadInput {
                slot,
                component,
                index: Some(index),
                ..
            } => (slot, component, index, false),
            Kind::ReadOutput {
                slot,
                component,
                index: Some(index),
                ..
            } => (slot, component, index, true),
            _ => return None,
        };
        let known = builder.known(index);
        if known.is_none() && self.machine.indexes_slots() {
            return None;
        }
        let at = |further: u32| {
            let mut one = kind.clone();
            if let Kind::ReadInput { slot, index, .. } | Kind::ReadOutput { slot, index, .. } =
                &mut one
            {
                *slot += further as Slot;
                *index = None;
            }
            one
        };
        if let Some(known) = known {
            let read = builder.define(at(known as u32), widths.iter().copied());
            return Some(read.iter().collect());
        }
        let shader = builder.shader();
        let declared = match is_output {
            true => &shader.outputs,
            false => &shader.inputs,
        };
        let count = reach(declared, slot, component);
        let all: Vec<Vec<Value>> = (0..count)
            .map(|further| {
                let read = builder.define(at(further), widths.iter().copied());
                read.iter().collect()
            })
            .collect();
        let choose = |place: usize| {
            let candidates: Vec<Value> = all.iter().map(|values| values[place]).collect();
            crate::formulas::choose(builder, &candidates, index)
        };
        Some((0..widths.len()).map(choose).collect())
    }

    fn write_chosen_slot(&self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::WriteOutput {
            slot,
            component,
            index: Some(index),
            vertex,
            values,
        } = kind
        else {
            return Some(kind);
        };
        let at = |further: u32| Kind::WriteOutput {
            slot: slot + further as Slot,
            component,
            index: None,
            vertex,
            values,
        };
        if let Some(known) = builder.known(index) {
            return Some(at(known as u32));
        }
        if self.machine.indexes_slots() {
            return Some(kind);
        }
        for further in 0..reach(&builder.shader().outputs, slot, component) {
            let this = builder.integer(further);
            let is_this = builder.alu(Alu::IEqual, &[index, this]);
            builder.begin_if(is_this);
            builder.effect(at(further));
            builder.end();
        }
        None
    }

    /// The argument of the quad's pixel `index` names, found among the pixel's own and those
    /// across, down and both.
    fn quad_read(&self, builder: &mut Builder, value: Value, index: Value) -> Value {
        let own = builder.system(SystemValue::SubgroupInvocation);
        let apart = builder.alu(Alu::Xor, &[own, index]);
        let three = builder.integer(3);
        let apart = builder.alu(Alu::And, &[apart, three]);
        let swaps = [
            SubgroupOperation::QuadSwapHorizontal,
            SubgroupOperation::QuadSwapVertical,
            SubgroupOperation::QuadSwapDiagonal,
        ];
        let width = builder.width(value);
        let mut found = value;
        for (place, operation) in (1..).zip(swaps) {
            let kind = Kind::Subgroup {
                operation,
                value: Some(value),
                index: None,
                cluster: 0,
            };
            let other = builder.one(kind, width);
            let is_it = self.with(builder, Alu::IEqual, apart, place);
            found = self.select(builder, is_it, other, found);
        }
        found
    }

    /// `sample` with an offset the machine takes, or none and its place moved instead.
    fn placed_sample(&self, builder: &mut Builder, sample: &Sample) -> Option<Sample> {
        if sample.offset.as_slice().is_empty() {
            return None;
        }
        let range = self.machine.offsets(sample.kind);
        let is_taken = |&offset: &Value| match known_signed(builder, offset) {
            Some(offset) => (range.least..=range.greatest).contains(&offset),
            None => range.computed,
        };
        if sample.offset.as_slice().iter().all(is_taken) {
            return None;
        }
        let mut moved = sample.clone();
        moved.offset = Few::EMPTY;
        if sample.kind == SampleKind::Fetch {
            for (place, &offset) in moved
                .coordinates
                .as_mut_slice()
                .iter_mut()
                .zip(sample.offset.as_slice())
            {
                *place = builder.iadd(*place, offset);
            }
            return Some(moved);
        }
        let level = self.whole_level(builder, sample);
        let sizes = builder.several(
            Kind::QueryImage {
                image: sample.image,
                shape: sample.shape,
                query: ImageQuery::Size,
                level: Some(level),
            },
            Width::W32,
            sample.shape.offsets(),
        );
        for ((place, &offset), size) in moved
            .coordinates
            .as_mut_slice()
            .iter_mut()
            .zip(sample.offset.as_slice())
            .zip(sizes)
        {
            let offset = builder.alu_to(Alu::SToF, &[offset], Width::W32);
            let size = builder.alu_to(Alu::UToF, &[size], Width::W32);
            let share = self.alu(builder, Alu::FDiv, &[offset, size]);
            *place = builder.fadd(*place, share);
        }
        Some(moved)
    }

    /// The level `sample` reads most of, as an integer.
    fn whole_level(&self, builder: &mut Builder, sample: &Sample) -> Value {
        let level = match (sample.kind, &sample.level) {
            (SampleKind::Gather(_), _) | (_, Level::Base | Level::Gradient(..)) => {
                return builder.integer(0);
            }
            (_, &Level::Explicit(level)) => level,
            (_, Level::Implicit | Level::Bias(_)) => {
                let mut place = Few::EMPTY;
                for &axis in &sample.coordinates.as_slice()[..sample.shape.offsets()] {
                    place.push(axis);
                }
                let asked = Sample {
                    kind: SampleKind::QueryLevel,
                    coordinates: place,
                    level: Level::Implicit,
                    compare: None,
                    offset: Few::EMPTY,
                    least_level: None,
                    residency: false,
                    ..sample.clone()
                };
                builder.several(Kind::Sample(Box::new(asked)), Width::W32, 2)[0]
            }
        };
        let nearest = builder.alu(Alu::FRoundEven, &[level]);
        self.alu_to(builder, Alu::FToU, &[nearest], Width::W32)
    }
}

impl Rewriter for Lowerer<'_> {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        match &kind {
            Kind::Write { .. } => self.write(builder, kind),
            Kind::WriteOutput { .. } => self.write_chosen_slot(builder, kind),
            _ => Some(kind),
        }
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let one = |value: Value| Some(alloc::vec![value]);
        match kind {
            &Kind::Constant(bits) => one(builder.constant(bits, widths[0])),
            Kind::Alu {
                alu,
                arguments,
                exact,
            } => {
                let before = builder.set_exact(*exact);
                let value = self.alu_to(builder, *alu, arguments.as_slice(), widths[0]);
                builder.set_exact(before);
                one(value)
            }
            Kind::ReadInput { .. } | Kind::ReadOutput { .. } => {
                self.chosen_slot(builder, kind, widths)
            }
            Kind::Read { .. } => self.read(builder, kind, widths),
            Kind::Atomic { .. } => self.atomic(builder, kind, widths),
            &Kind::Subgroup {
                operation: SubgroupOperation::QuadRead,
                value: Some(value),
                index: Some(index),
                ..
            } if builder.known(index).is_none() && !self.machine.reads_any_of_a_quad() => {
                one(self.quad_read(builder, value, index))
            }
            Kind::Sample(sample) => {
                let moved = self.placed_sample(builder, sample)?;
                let kind = Kind::Sample(Box::new(moved));
                Some(
                    builder
                        .define(kind, widths.iter().copied())
                        .iter()
                        .collect(),
                )
            }
            _ => None,
        }
    }
}
