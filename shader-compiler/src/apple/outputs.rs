//! What a vertex shader ends with: it hands its outputs on a word at a time, in the order the
//! hardware takes them: the place, what goes to fragments in perspective, flat and straight
//! across the screen, the point's size, the layer with the viewport, and the distances to clip
//! at.

use super::AppleOptions;
use super::prepare::{IS_LAST, Prepared, own};
use crate::builder::Builder;
use crate::ir::{Interpolation, Kind, Own, Shader, Slot, Value, Varying, Width, slot};
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// A slot that goes from vertices to fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Linked {
    pub slot: Slot,
    pub interpolation: Interpolation,
    /// How many components, from the first on.
    pub components: u8,
}

/// Where a slot is among what a vertex hands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HandedOn {
    pub linked: Linked,
    /// The first of its words, the place's counted in.
    pub first: u8,
}

const COMPONENTS: u8 = 4;

/// How many distances to clip at there are among `outputs`.
pub(super) fn clip_distances(outputs: &[Varying]) -> u8 {
    outputs
        .iter()
        .filter(|varying| (slot::CLIP_DISTANCE..slot::CULL_DISTANCE).contains(&varying.slot))
        .map(|varying| {
            let slots = (varying.slot - slot::CLIP_DISTANCE) as u8 + varying.slots.max(1) as u8 - 1;
            slots * COMPONENTS + (u8::BITS - varying.components.leading_zeros()) as u8
        })
        .max()
        .unwrap_or(0)
}

/// What is handed on to fragments, in the hardware's order and from the word after the place.
fn arranged(varyings: &[Linked]) -> Vec<HandedOn> {
    let kind = |linked: &Linked| match linked.interpolation {
        Interpolation::Smooth => 0,
        Interpolation::Flat | Interpolation::PerVertex => 1,
        Interpolation::Linear => 2,
    };
    let mut ordered = varyings.to_vec();
    ordered.sort_by_key(kind);
    let mut next = COMPONENTS;
    ordered
        .into_iter()
        .map(|linked| {
            let first = next;
            next += linked.components;
            HandedOn { linked, first }
        })
        .collect()
}

struct Writer {
    clip_distances: u8,
    handed: Vec<HandedOn>,
    outputs: BTreeMap<(Slot, u8), Value>,
    words: u8,
}

/// Has a vertex shader, whose outputs all are at its end, hand them on.
pub(super) fn write_outputs(
    shader: &mut Shader,
    options: &AppleOptions<'_>,
    prepared: &mut Prepared,
) {
    let mut writer = Writer {
        clip_distances: clip_distances(&shader.outputs),
        handed: arranged(options.varyings),
        outputs: BTreeMap::new(),
        words: 0,
    };
    rewrite(shader, &mut writer);
    prepared.words = writer.words;
    prepared.handed = writer.handed;
}

impl Rewriter for Writer {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        match kind {
            Kind::WriteOutput {
                slot,
                component,
                values,
                ..
            } => {
                for (component, &value) in (component..).zip(values.as_slice()) {
                    self.outputs.insert((slot, component), value);
                }
                None
            }
            Kind::Return => {
                self.write_all(builder);
                Some(Kind::Return)
            }
            kind => Some(kind),
        }
    }
}

impl Writer {
    fn output(&self, builder: &mut Builder, slot: Slot, component: u8) -> Value {
        let known = self.outputs.get(&(slot, component)).copied();
        known.unwrap_or_else(|| builder.integer(0))
    }

    fn write_all(&mut self, builder: &mut Builder) {
        let mut words: Vec<Value> = (0..COMPONENTS)
            .map(|component| self.output(builder, slot::POSITION, component))
            .collect();
        for handed in &self.handed {
            let linked = handed.linked;
            for component in 0..linked.components {
                words.push(self.output(builder, linked.slot, component));
            }
        }
        if self.outputs.contains_key(&(slot::POINT_SIZE, 0)) {
            words.push(self.output(builder, slot::POINT_SIZE, 0));
        }
        let has = |slot: Slot| self.outputs.contains_key(&(slot, 0));
        if has(slot::LAYER) || has(slot::VIEWPORT) {
            const HALF: u32 = 16;
            let both = [slot::LAYER, slot::VIEWPORT].map(|slot| self.output(builder, slot, 0));
            words.push(crate::formulas::pack(builder, &both, HALF));
        }
        for distance in 0..self.clip_distances {
            let slot = slot::CLIP_DISTANCE + Slot::from(distance / COMPONENTS);
            words.push(self.output(builder, slot, distance % COMPONENTS));
        }
        self.words = words.len() as u8;
        let last = words.len() - 1;
        for (place, value) in words.into_iter().enumerate() {
            let is_last = if place == last { IS_LAST } else { 0 };
            effect(
                builder,
                own::HAND_ON,
                crate::ir::number(place) | is_last,
                &[value],
            );
        }
    }
}

/// Adds an operation of this back end's own that does something.
pub(super) fn effect(builder: &mut Builder, number: u16, detail: u32, arguments: &[Value]) {
    debug_assert!(
        arguments
            .iter()
            .all(|&value| builder.width(value) == Width::W32)
    );
    builder.effect(Kind::Own(Box::new(Own {
        number,
        detail,
        arguments: arguments.to_vec(),
        is_effect: true,
        differs: false,
        is_shared: false,
    })));
}
