//! What a fragment shader ends with: its samples go through the tests of depth and stencil
//! exactly once, and then its colours into the tile's memory.

use super::instruction::written;
use super::outputs::effect;
use super::prepare::{Prepared, own};
use super::targets::write_colour;
use super::{AppleOptions, has_effects};
use crate::builder::Builder;
use crate::ir::{Alu, Kind, Local, LocalArray, Shader, Slot, Stage, Value, Width, slot};
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// What a fragment must wait for of those before it at the same pixel.
mod earlier {
    pub(super) const TESTS: u32 = 1;
    pub(super) const COLOURS: u32 = 0xC;
}

struct Ender<'a> {
    options: &'a AppleOptions<'a>,
    prepared: &'a mut Prepared,
    outputs: BTreeMap<(Slot, u8), Value>,
    /// Whether the samples were tested when the shader started.
    is_tested: bool,
    /// Whether the shader gave the fragment up after that.
    is_given_up: Option<Local>,
    has_effects: bool,
    gives_up: bool,
}

fn wait_for(builder: &mut Builder, what: u32) {
    effect(builder, own::WAIT_FOR_PIXELS, what, &[]);
}

/// Has a fragment shader, whose outputs all are at its end, test its samples and write its
/// colours.
pub(super) fn write_ends(shader: &mut Shader, options: &AppleOptions<'_>, prepared: &mut Prepared) {
    let mut gives_up = false;
    let mut writes_depth = false;
    shader.body.for_each(&mut |operation| {
        gives_up |= matches!(operation.kind, Kind::Demote(_));
        if let Kind::WriteOutput { slot, .. } = operation.kind {
            writes_depth |= matches!(slot, slot::FRAGMENT_DEPTH | slot::FRAGMENT_STENCIL);
            gives_up |= slot == slot::SAMPLE_MASK;
        }
    });
    let has_effects = has_effects(shader);
    let is_early = shader.execution.early_tests;
    let is_tested = is_early && (gives_up || writes_depth || has_effects);
    let is_given_up = (is_tested && gives_up).then(|| {
        let local = Local(crate::ir::number(shader.locals.len()));
        shader.locals.push(LocalArray {
            width: Width::Bool,
            length: 1,
        });
        local
    });
    prepared.tests_samples |= gives_up || writes_depth || has_effects;
    let mut ender = Ender {
        options,
        prepared,
        outputs: BTreeMap::new(),
        is_tested,
        is_given_up,
        has_effects,
        gives_up,
    };
    rewrite(shader, &mut ender);
    if is_tested {
        start_tested(shader, ender.prepared, is_given_up);
    }
}

/// Tests the samples before all else.
fn start_tested(shader: &mut Shader, prepared: &Prepared, is_given_up: Option<Local>) {
    let body = core::mem::take(&mut shader.body);
    let mut builder = Builder::new(core::mem::replace(shader, Shader::new(Stage::Fragment)));
    if let Some(local) = is_given_up {
        let zero = builder.integer(0);
        let no = builder.truth(false);
        builder.write_local(local, zero, no);
    }
    wait_for(&mut builder, earlier::TESTS);
    let samples = prepared.samples(&mut builder);
    effect(&mut builder, own::TEST_SAMPLES, 0, &[samples, samples]);
    *shader = builder.finish();
    shader.body.operations.pop();
    shader.body.operations.extend(body.operations);
}

impl Rewriter for Ender<'_> {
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
            Kind::Demote(condition) => {
                let Some(local) = self.is_given_up else {
                    return Some(Kind::Demote(condition));
                };
                let zero = builder.integer(0);
                let given_up = match condition {
                    Some(condition) => {
                        let before = builder.read_local(local, zero);
                        builder.alu(Alu::Or, &[before, condition])
                    }
                    None => builder.truth(true),
                };
                builder.write_local(local, zero, given_up);
                None
            }
            Kind::Return => {
                self.end(builder);
                Some(Kind::Return)
            }
            kind => Some(kind),
        }
    }
}

impl Ender<'_> {
    /// The samples the colours are written for.
    fn tested(&mut self, builder: &mut Builder) -> Value {
        let samples = self.prepared.samples(builder);
        let mask = self.outputs.get(&(slot::SAMPLE_MASK, 0)).copied();
        if let Some(local) = self.is_given_up {
            let zero = builder.integer(0);
            let is_given_up = builder.read_local(local, zero);
            let left = builder.select(is_given_up, zero, samples);
            return match mask {
                Some(mask) => builder.alu(Alu::And, &[left, mask]),
                None => left,
            };
        }
        if self.is_tested {
            return samples;
        }
        if let Some(mask) = mask {
            let others = builder.alu(Alu::Not, &[mask]);
            let others = builder.alu(Alu::And, &[others, samples]);
            let none = builder.integer(0);
            effect(builder, own::TEST_SAMPLES, 0, &[others, none]);
        }
        let depth = self.outputs.get(&(slot::FRAGMENT_DEPTH, 0)).copied();
        let stencil = self.outputs.get(&(slot::FRAGMENT_STENCIL, 0)).copied();
        let depth = match (depth, stencil) {
            (None, None) if self.has_effects => Some(self.prepared.position(builder, 2)),
            _ => depth,
        };
        let kinds = if depth.is_some() { written::DEPTH } else { 0 }
            | if stencil.is_some() {
                written::STENCIL
            } else {
                0
            };
        if kinds != 0 {
            wait_for(builder, earlier::TESTS);
            let mut arguments = alloc::vec![samples];
            arguments.extend(depth);
            arguments.extend(stencil);
            effect(builder, own::WRITE_DEPTH, kinds.into(), &arguments);
        } else if self.gives_up {
            wait_for(builder, earlier::TESTS);
            effect(builder, own::TEST_SAMPLES, 0, &[samples, samples]);
        }
        samples
    }

    fn colour(&self, builder: &mut Builder, slot: Slot) -> Option<Vec<Value>> {
        let parts = [0, 1, 2, 3].map(|part| self.outputs.get(&(slot, part)).copied());
        if parts.iter().all(Option::is_none) {
            return None;
        }
        let missing = builder.integer(0);
        Some(parts.map(|part| part.unwrap_or(missing)).to_vec())
    }

    fn end(&mut self, builder: &mut Builder) {
        let samples = self.tested(builder);
        let none = builder.integer(0);
        let second = self
            .colour(builder, slot::SECOND_COLOUR)
            .unwrap_or_else(|| alloc::vec![none; 4]);
        let mut has_waited = false;
        for (place, target) in (0u8..).zip(self.options.targets) {
            let Some(target) = target else {
                continue;
            };
            let Some(colour) = self.colour(builder, place.into()) else {
                continue;
            };
            if !has_waited {
                wait_for(builder, earlier::COLOURS);
                has_waited = true;
            }
            write_colour(
                builder,
                self.prepared,
                (place, &target),
                (&colour, &second),
                samples,
            );
        }
    }
}
