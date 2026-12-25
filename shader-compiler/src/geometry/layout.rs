//! Where the outputs of a stage are in memory for the next one.

use crate::builder::Builder;
use crate::ir::{Access, Alu, Few, Kind, Number, Slot, Space, Value, Varying, Width};
use crate::passes::hardware::{as_word, from_word};
use crate::steps::code;
use alloc::collections::BTreeMap;

const COMPONENTS: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    offset: u32,
    /// The bytes of a component, four or eight.
    size: u32,
    number: Number,
}

/// The places of slots in a record.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Layout {
    places: BTreeMap<Slot, Place>,
    pub bytes: u32,
}

/// A component of a slot, or of one an index further.
#[derive(Debug, Clone, Copy)]
pub(super) struct Component {
    pub slot: Slot,
    pub component: u8,
    pub index: Option<Value>,
}

const fn number_of(varying: &Varying) -> Number {
    match (varying.float, varying.signed) {
        (true, _) => Number::Float,
        (false, true) => Number::Signed,
        (false, false) => Number::Unsigned,
    }
}

impl Layout {
    /// The places of those of `outputs` that `is_wanted` says.
    pub(super) fn of(outputs: &[Varying], is_wanted: impl Fn(&Varying) -> bool) -> Self {
        let mut places: BTreeMap<Slot, Place> = BTreeMap::new();
        for varying in outputs.iter().filter(|varying| is_wanted(varying)) {
            for slot in varying.slot..varying.slot + varying.slots.max(1) {
                let size = varying.width.bytes().max(4);
                let place = places.entry(slot).or_insert(Place {
                    offset: 0,
                    size,
                    number: number_of(varying),
                });
                place.size = place.size.max(size);
            }
        }
        let mut bytes = 0;
        for place in places.values_mut() {
            place.offset = bytes;
            bytes += place.size * COMPONENTS;
        }
        Self { places, bytes }
    }

    pub(super) fn has(&self, slot: Slot) -> bool {
        self.places.contains_key(&slot)
    }

    /// The bytes of a record a component takes.
    pub(super) fn bytes_of(&self, slot: Slot, component: u8) -> Option<core::ops::Range<u32>> {
        let place = self.places.get(&slot)?;
        let start = place.offset + u32::from(component) * place.size;
        Some(start..start + place.size)
    }

    fn address(
        &self,
        builder: &mut Builder,
        record: Value,
        at: Component,
    ) -> Option<(Value, Place)> {
        let place = *self.places.get(&at.slot)?;
        let offset = place.offset + u32::from(at.component) * place.size;
        let start = code::after_known(builder, record, offset);
        let address = match at.index {
            Some(index) => code::element(builder, start, index, place.size * COMPONENTS),
            None => start,
        };
        Some((address, place))
    }

    /// A component of the record at `record`; zero where nothing was written.
    pub(super) fn read(
        &self,
        builder: &mut Builder,
        record: Value,
        at: Component,
        width: Width,
    ) -> Value {
        let Some((address, place)) = self.address(builder, record, at) else {
            return builder.constant(0, width);
        };
        let held = match place.size {
            8 => Width::W64,
            _ => Width::W32,
        };
        let read = Kind::Read {
            space: Space::Global,
            address,
            alignment: 4,
            access: Access::default(),
        };
        let word = builder.one(read, held);
        match (held, width) {
            (Width::W64, Width::W64) => word,
            (Width::W64, _) => {
                let low = builder.alu_to(Alu::Low, &[word], Width::W32);
                from_word(builder, low, width, false)
            }
            (_, Width::W64) => code::wide(builder, word),
            _ => from_word(builder, word, width, place.number == Number::Float),
        }
    }

    /// Writes a component of the record at `record`; what the next stage doesn't take is
    /// dropped.
    pub(super) fn write(&self, builder: &mut Builder, record: Value, at: Component, value: Value) {
        let Some((address, place)) = self.address(builder, record, at) else {
            return;
        };
        let word = match (builder.width(value), place.size) {
            (Width::W64, _) => value,
            (_, 8) => {
                let word = as_word(builder, value, Number::Unsigned);
                code::wide(builder, word)
            }
            _ => as_word(builder, value, place.number),
        };
        builder.effect(Kind::Write {
            space: Space::Global,
            address,
            values: Few::new(&[word]),
            alignment: 4,
            access: Access {
                coherent: true,
                ..Access::default()
            },
        });
    }
}
