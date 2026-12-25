//! Leaves out primitives that are outside by their own cull distances.

use super::layout::{Component, Layout};
use crate::builder::Builder;
use crate::ir::{Alu, Slot, Value, Varying, Width, slot};
use crate::steps::code;
use alloc::vec::Vec;

const CULL_SLOTS: core::ops::Range<Slot> = slot::CULL_DISTANCE..slot::CULL_DISTANCE + 2;

/// The cull distances a stage gives.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Culling(Vec<(Slot, u8)>);

/// Whether a slot is of cull distances.
pub(super) fn is_cull_distance(varying: &Varying) -> bool {
    CULL_SLOTS.contains(&varying.slot)
}

impl Culling {
    pub(super) fn of(outputs: &[Varying]) -> Self {
        let mut distances = Vec::new();
        for varying in outputs.iter().filter(|varying| is_cull_distance(varying)) {
            for slot in varying.slot..varying.slot + varying.slots.max(1) {
                let has = |component: &u8| varying.components >> component & 1 != 0;
                distances.extend((0..4).filter(has).map(|component| (slot, component)));
            }
        }
        Self(distances)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether the primitive of the vertices at `records` is outside: some distance of all of
    /// them is negative or no number.
    pub(super) fn is_outside(
        &self,
        builder: &mut Builder,
        layout: &Layout,
        records: &[Value],
    ) -> Value {
        let zero = builder.float(0.0, Width::W32);
        let mut is_outside = builder.truth(false);
        for &(slot, component) in &self.0 {
            let mut is_all = builder.truth(true);
            for &record in records {
                let at = Component {
                    slot,
                    component,
                    index: None,
                };
                let distance = layout.read(builder, record, at, Width::W32);
                let is_inside = builder.alu(Alu::FLessEqual, &[zero, distance]);
                let is_beyond = builder.not(is_inside);
                is_all = code::both(builder, is_all, is_beyond);
            }
            is_outside = builder.alu(Alu::Or, &[is_outside, is_all]);
        }
        is_outside
    }
}
