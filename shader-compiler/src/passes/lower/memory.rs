//! Memory accesses a GPU has no instruction for: values it only reaches as whole words, places
//! that aren't aligned, and atomic operations made of a compare-and-exchange.

use super::Lowerer;
use crate::builder::Builder;
use crate::ir::{Access, Alu, AtomicOperation, Few, Kind, Space, Value, Width};
use alloc::vec::Vec;

const WORD: u32 = 4;

/// A place in memory and how it is reached.
#[derive(Clone, Copy)]
struct Place {
    space: Space,
    address: Value,
    alignment: u32,
    access: Access,
}

impl Place {
    fn after(self, builder: &mut Builder, bytes: u32) -> Self {
        Self {
            address: builder.iadd_constant(self.address, bytes),
            alignment: alignment_after(self.alignment, bytes),
            ..self
        }
    }

    fn read(self, builder: &mut Builder, width: Width) -> Value {
        let kind = Kind::Read {
            space: self.space,
            address: self.address,
            alignment: self.alignment,
            access: self.access,
        };
        builder.one(kind, width)
    }

    fn write(self, builder: &mut Builder, values: Few) {
        builder.effect(Kind::Write {
            space: self.space,
            address: self.address,
            values,
            alignment: self.alignment,
            access: self.access,
        });
    }

    /// Whether another invocation may change what is beside it meanwhile.
    fn is_shared(self) -> bool {
        matches!(
            self.space,
            Space::Global | Space::Buffer(_) | Space::Shared | Space::TaskPayload
        )
    }
}

/// What an address is a multiple of, `bytes` after one that is a multiple of `alignment`.
fn alignment_after(alignment: u32, bytes: u32) -> u32 {
    match bytes {
        0 => alignment,
        _ => alignment.min(1 << bytes.trailing_zeros()),
    }
}

impl Lowerer<'_> {
    fn reaches_all(&self, space: &Space, alignment: u32, widths: &[Width]) -> bool {
        let mut at = 0;
        widths.iter().all(|&width| {
            let alignment = alignment_after(alignment, at);
            at += width.bytes();
            self.machine.reaches(space, width, alignment)
        })
    }

    pub(super) fn read(
        &self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let &Kind::Read {
            space,
            address,
            alignment,
            access,
        } = kind
        else {
            return None;
        };
        if self.reaches_all(&space, alignment, widths) {
            return None;
        }
        let first = Place {
            space,
            address,
            alignment,
            access,
        };
        let mut at = 0;
        let mut last: Option<(u32, Value)> = None;
        let mut values = Vec::with_capacity(widths.len());
        for &width in widths {
            let is_in_word = matches!(width, Width::W8 | Width::W16) && at % width.bytes() == 0;
            let alignment = alignment_after(alignment, at);
            let is_reached = self.machine.reaches(&space, width, alignment);
            if is_in_word && !is_reached && first.alignment >= WORD {
                let start = at / WORD * WORD;
                let word = match last {
                    Some((known, word)) if known == start => word,
                    _ => {
                        let place = first.after(builder, start);
                        place.read(builder, Width::W32)
                    }
                };
                last = Some((start, word));
                let moved = self.with(builder, Alu::ShiftRight, word, u64::from((at - start) * 8));
                values.push(self.alu_to(builder, Alu::UToU, &[moved], width));
            } else {
                let place = first.after(builder, at);
                values.push(self.read_one(builder, place, width));
            }
            at += width.bytes();
        }
        Some(values)
    }

    fn read_one(&self, builder: &mut Builder, place: Place, width: Width) -> Value {
        if self.machine.reaches(&place.space, width, place.alignment) {
            return place.read(builder, width);
        }
        let half = match width {
            Width::Bool => {
                let word = self.read_one(builder, place, Width::W32);
                return self.with(builder, Alu::INotEqual, word, 0);
            }
            Width::W64 => Width::W32,
            Width::W32 if place.alignment >= WORD => return place.read(builder, width),
            Width::W32 if !self.reaches_part(&place) => return self.read_across(builder, place),
            Width::W32 => Width::W16,
            Width::W16 if place.alignment < 2 => Width::W8,
            _ => {
                let (word, shift) = self.word_around(builder, place);
                let word = self.read_one(builder, word, Width::W32);
                let moved = self.alu(builder, Alu::ShiftRight, &[word, shift]);
                return self.alu_to(builder, Alu::UToU, &[moved], width);
            }
        };
        let low = self.read_one(builder, place, half);
        let next = place.after(builder, half.bytes());
        let high = self.read_one(builder, next, half);
        Self::join(builder, low, high)
    }

    /// Whether the machine reaches less than a word in this place.
    fn reaches_part(&self, place: &Place) -> bool {
        let part = |width: Width| {
            place.alignment >= width.bytes()
                && self
                    .machine
                    .reaches(&place.space, width, place.alignment.min(width.bytes()))
        };
        part(Width::W16) || part(Width::W8)
    }

    /// The word `place` is in, and how many bits up in it.
    fn word_around(&self, builder: &mut Builder, place: Place) -> (Place, Value) {
        let low = match builder.width(place.address) {
            Width::W64 => builder.alu(Alu::Low, &[place.address]),
            _ => place.address,
        };
        let within = self.with(builder, Alu::And, low, u64::from(WORD - 1));
        let shift = self.with(builder, Alu::ShiftLeft, within, 3);
        let address = self.with(builder, Alu::And, place.address, !u64::from(WORD - 1));
        let word = Place {
            address,
            alignment: WORD,
            ..place
        };
        (word, shift)
    }

    /// A word at any address, out of the one or two words it is in.
    fn read_across(&self, builder: &mut Builder, place: Place) -> Value {
        let (first, shift) = self.word_around(builder, place);
        let end = Place {
            address: builder.iadd_constant(place.address, WORD - 1),
            ..place
        };
        let (last, _) = self.word_around(builder, end);
        let low = first.read(builder, Width::W32);
        let high = last.read(builder, Width::W32);
        let both = Self::join(builder, low, high);
        let moved = self.alu(builder, Alu::ShiftRight, &[both, shift]);
        builder.alu(Alu::Low, &[moved])
    }

    pub(super) fn write(&self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::Write {
            space,
            address,
            values,
            alignment,
            access,
        } = kind
        else {
            return Some(kind);
        };
        let values = values.as_slice();
        let widths: Vec<Width> = values.iter().map(|&value| builder.width(value)).collect();
        if self.reaches_all(&space, alignment, &widths) {
            return Some(kind);
        }
        let first = Place {
            space,
            address,
            alignment,
            access,
        };
        let mut at = 0;
        let mut rest = values;
        while let Some((&value, others)) = rest.split_first() {
            let place = first.after(builder, at);
            let width = builder.width(value);
            if place.alignment >= WORD
                && !self.machine.reaches(&space, width, place.alignment)
                && let Some((word, count)) = Self::packed_word(builder, rest)
            {
                self.write_one(builder, place, word);
                rest = &rest[count..];
                at += WORD;
                continue;
            }
            self.write_one(builder, place, value);
            rest = others;
            at += width.bytes();
        }
        None
    }

    /// The first of `values` as one word when they fill it exactly, and how many they are.
    fn packed_word(builder: &mut Builder, values: &[Value]) -> Option<(Value, usize)> {
        let (low, first) = Self::packed_half(builder, values)?;
        let (high, second) = Self::packed_half(builder, &values[first..])?;
        Some((Self::join(builder, low, high), first + second))
    }

    fn packed_half(builder: &mut Builder, values: &[Value]) -> Option<(Value, usize)> {
        let &first = values.first()?;
        match builder.width(first) {
            Width::W16 => Some((first, 1)),
            Width::W8 => {
                let &second = values.get(1)?;
                (builder.width(second) == Width::W8)
                    .then(|| (Self::join(builder, first, second), 2))
            }
            _ => None,
        }
    }

    fn write_one(&self, builder: &mut Builder, place: Place, value: Value) {
        let width = builder.width(value);
        if self.machine.reaches(&place.space, width, place.alignment) {
            place.write(builder, Few::new(&[value]));
            return;
        }
        match width {
            Width::Bool => {
                let word = self.counted(builder, value);
                self.write_one(builder, place, word);
            }
            Width::W32 if place.alignment >= WORD => place.write(builder, Few::new(&[value])),
            Width::W8 => self.write_part(builder, place, value),
            Width::W16 if place.alignment >= 2 => self.write_part(builder, place, value),
            _ => {
                let [low, high] = Self::halves(builder, value);
                self.write_one(builder, place, low);
                let next = place.after(builder, width.bytes() / 2);
                self.write_one(builder, next, high);
            }
        }
    }

    /// Changes a part of a word; where others may change the rest at the same time, with two
    /// atomic operations that leave it alone.
    fn write_part(&self, builder: &mut Builder, place: Place, value: Value) {
        let mask = builder.width(value).mask();
        let (word, shift) = self.word_around(builder, place);
        let wide = self.alu_to(builder, Alu::UToU, &[value], Width::W32);
        let new = self.alu(builder, Alu::ShiftLeft, &[wide, shift]);
        let mask = builder.constant(mask, Width::W32);
        let mask = self.alu(builder, Alu::ShiftLeft, &[mask, shift]);
        let others = self.alu(builder, Alu::Not, &[mask]);
        if place.is_shared() {
            for (operation, value) in [(AtomicOperation::And, others), (AtomicOperation::Or, new)] {
                builder.define(
                    Kind::Atomic {
                        space: word.space,
                        operation,
                        address: word.address,
                        value,
                        compare: None,
                    },
                    [Width::W32],
                );
            }
            return;
        }
        let old = word.read(builder, Width::W32);
        let kept = self.alu(builder, Alu::And, &[old, others]);
        let changed = self.alu(builder, Alu::Or, &[kept, new]);
        word.write(builder, Few::new(&[changed]));
    }

    pub(super) fn atomic(
        &self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let &Kind::Atomic {
            space,
            operation,
            address,
            value,
            ..
        } = kind
        else {
            return None;
        };
        let width = builder.width(value);
        if operation == AtomicOperation::CompareExchange
            || self.machine.combines(&space, operation, width)
        {
            return None;
        }
        let place = Place {
            space,
            address,
            alignment: width.bytes(),
            access: Access {
                coherent: true,
                volatile: true,
                constant: false,
            },
        };
        if operation == AtomicOperation::Store && widths.is_empty() {
            place.write(builder, Few::new(&[value]));
            return Some(Vec::new());
        }
        let first = place.read(builder, width);
        if operation == AtomicOperation::Load {
            return Some(alloc::vec![first; widths.len()]);
        }
        let (again, parameters) = builder.begin_loop(alloc::vec![first]);
        let expected = parameters.first;
        let new = match operation.alu() {
            Some(alu) => self.alu(builder, alu, &[expected, value]),
            None => value,
        };
        let exchange = Kind::Atomic {
            space,
            operation: AtomicOperation::CompareExchange,
            address,
            value: new,
            compare: Some(expected),
        };
        let found = builder.one(exchange, width);
        let is_other = self.alu(builder, Alu::INotEqual, &[found, expected]);
        builder.begin_if(is_other);
        builder.branch(again, alloc::vec![found]);
        builder.end();
        builder.effect(Kind::Yield(alloc::vec![found]));
        let found = builder.end_with([width]).first;
        Some(alloc::vec![found; widths.len()])
    }
}
