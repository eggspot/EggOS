//! Inputs and outputs nothing uses.

use crate::ir::{Kind, Shader, Slot, Varying};
use alloc::vec::Vec;

/// Where one operation reads or writes.
#[derive(Clone, Copy)]
struct Use {
    slot: Slot,
    is_output: bool,
    is_indexed: bool,
}

fn is_used(varying: &Varying, all: &[Varying], uses: &[Use], is_output: bool) -> bool {
    uses.iter()
        .filter(|used| used.is_output == is_output)
        .any(|used| {
            let reach = match used.is_indexed {
                true => all
                    .iter()
                    .filter(|first| first.slot == used.slot)
                    .map(|first| first.slots)
                    .max()
                    .unwrap_or(1),
                false => 1,
            };
            let last = varying.slot + varying.slots.max(1) - 1;
            let is_reached = varying.slot >= used.slot && varying.slot < used.slot + reach;
            is_reached || used.slot >= varying.slot && used.slot <= last && !used.is_indexed
        })
}

/// Takes the inputs that are never read and the outputs that are neither written nor captured
/// out of the shader's lists; whether there were any.
pub fn drop_unused_varyings(shader: &mut Shader) -> bool {
    let mut uses = Vec::new();
    shader.body.for_each(&mut |operation| {
        let (slot, index, is_output) = match &operation.kind {
            Kind::ReadInput { slot, index, .. } => (*slot, index, false),
            Kind::ReadOutput { slot, index, .. } | Kind::WriteOutput { slot, index, .. } => {
                (*slot, index, true)
            }
            _ => return,
        };
        uses.push(Use {
            slot,
            is_output,
            is_indexed: index.is_some(),
        });
    });
    uses.extend(shader.captures.iter().map(|capture| Use {
        slot: capture.slot,
        is_output: true,
        is_indexed: false,
    }));
    let before = shader.inputs.len() + shader.outputs.len();
    let inputs = shader.inputs.clone();
    let outputs = shader.outputs.clone();
    shader
        .inputs
        .retain(|varying| is_used(varying, &inputs, &uses, false));
    shader
        .outputs
        .retain(|varying| is_used(varying, &outputs, &uses, true));
    shader.inputs.len() + shader.outputs.len() < before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Few, InputPlace, Operation, Results, Stage, Value, Width};

    fn read(shader: &mut Shader, slot: Slot, index: Option<Value>) {
        let results = shader.define([Width::W32]);
        shader.body.operations.push(Operation {
            results,
            kind: Kind::ReadInput {
                slot,
                component: 0,
                index,
                vertex: None,
                place: InputPlace::Declared,
            },
        });
    }

    #[test]
    fn keeps_what_is_read_and_what_an_index_reaches() {
        let mut shader = Shader::new(Stage::Fragment);
        for slot in 0..6 {
            shader.inputs.push(Varying {
                slots: if slot == 2 { 3 } else { 1 },
                ..Varying::float(slot, 1)
            });
        }
        read(&mut shader, 0, None);
        let index = shader.define([Width::W32]).first;
        read(&mut shader, 2, Some(index));
        assert!(drop_unused_varyings(&mut shader));
        let left: Vec<Slot> = shader.inputs.iter().map(|varying| varying.slot).collect();
        assert_eq!(left, [0, 2, 3, 4]);
        assert!(!drop_unused_varyings(&mut shader));
    }

    #[test]
    fn keeps_outputs_that_are_only_captured() {
        let mut shader = Shader::new(Stage::Vertex);
        for slot in 0..3 {
            shader.outputs.push(Varying::float(slot, 0b1111));
        }
        let value = shader.define([Width::W32]).first;
        shader.body.operations.push(Operation {
            results: Results::NONE,
            kind: Kind::WriteOutput {
                slot: 0,
                component: 0,
                index: None,
                vertex: None,
                values: Few::new(&[value]),
            },
        });
        shader.captures.push(crate::ir::Capture {
            slot: 2,
            component: 0,
            components: 4,
            buffer: 0,
            offset: 0,
            stream: 0,
        });
        assert!(drop_unused_varyings(&mut shader));
        let left: Vec<Slot> = shader.outputs.iter().map(|varying| varying.slot).collect();
        assert_eq!(left, [0, 2]);
    }
}
