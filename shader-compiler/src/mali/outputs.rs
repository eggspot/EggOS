//! What a vertex shader ends with: the hardware takes a vertex from memory, where the shader
//! writes the place on the screen itself and what goes to the fragments.

use super::prepare::{Prepared, filled, own};
use super::{CompileError, MaliOptions, UserData, VertexPart};
use crate::builder::Builder;
use crate::ir::{Alu, Kind, Own, Shader, Slot, Value, Width, slot};
use crate::passes::hardware::ask;
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Where in a buffer of vertices something is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Handed {
    /// Whether it goes to fragments, and not to what places primitives.
    pub is_varying: bool,
    pub offset: u32,
}

impl Handed {
    const VARYING: u32 = 1 << 31;

    const fn detail(self) -> u32 {
        self.offset | if self.is_varying { Self::VARYING } else { 0 }
    }

    pub(super) const fn of(detail: u32) -> Self {
        Self {
            is_varying: detail & Self::VARYING != 0,
            offset: detail & !Self::VARYING,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Position,
    /// The point's size, the layer and the primitive's number.
    Attributes,
    Varyings,
}

struct Writer<'a> {
    options: &'a MaliOptions<'a>,
    prepared: &'a mut Prepared,
    outputs: BTreeMap<(Slot, u8), Value>,
}

/// Has a vertex shader, whose outputs all are at its end, write them to memory.
pub(super) fn write_outputs(
    shader: &mut Shader,
    options: &MaliOptions<'_>,
    prepared: &mut Prepared,
) -> Result<(), CompileError> {
    let mut chooses_viewport = false;
    shader.body.for_each(&mut |operation| {
        chooses_viewport |= matches!(
            operation.kind,
            Kind::WriteOutput {
                slot: slot::VIEWPORT,
                ..
            }
        );
    });
    if chooses_viewport {
        return Err(CompileError::Unsupported("a viewport the shader chooses"));
    }
    let mut writer = Writer {
        options,
        prepared,
        outputs: BTreeMap::new(),
    };
    rewrite(shader, &mut writer);
    Ok(())
}

impl Rewriter for Writer<'_> {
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

impl Writer<'_> {
    fn write_all(&mut self, builder: &mut Builder) {
        let is_whole = self.options.generation.has_whole_vertices();
        let asked = is_whole.then(|| ask(builder, own::OUTPUTS, 0, &[], false, Width::W32));
        for (bit, part) in [
            (1, Part::Position),
            (2, Part::Attributes),
            (4, Part::Varyings),
        ] {
            let is_wanted = match self.options.part {
                VertexPart::All => true,
                VertexPart::Positions => part != Part::Varyings,
                VertexPart::Varyings => part == Part::Varyings,
            };
            if !is_wanted || !self.has(part) {
                continue;
            }
            if let Some(asked) = asked {
                let bit = builder.integer(bit);
                let is_asked = builder.alu(Alu::And, &[asked, bit]);
                let is_asked = builder.is_nonzero(is_asked);
                builder.begin_if(is_asked);
            }
            match part {
                Part::Position => self.write_position(builder),
                Part::Attributes => self.write_attributes(builder),
                Part::Varyings => self.write_varyings(builder),
            }
            if asked.is_some() {
                builder.end();
            }
        }
    }

    fn has(&self, part: Part) -> bool {
        self.outputs.keys().any(|&(slot, _)| match part {
            Part::Position => slot == slot::POSITION,
            Part::Attributes => {
                matches!(slot, slot::POINT_SIZE | slot::LAYER | slot::PRIMITIVE_ID)
            }
            Part::Varyings => self
                .options
                .varyings
                .iter()
                .any(|linked| linked.slot == slot),
        })
    }

    /// Where this vertex has its part.
    fn address(&mut self, builder: &mut Builder, part: Part) -> Value {
        const PARTS_BEFORE_ATTRIBUTES: u32 = 4;
        let is_whole = self.options.generation.has_whole_vertices();
        let place = self.prepared.filled(builder, filled::OUTPUT_PLACE);
        let place = match part {
            Part::Attributes => builder.iadd_constant(place, PARTS_BEFORE_ATTRIBUTES),
            _ => place,
        };
        let buffer = u32::from(is_whole && part == Part::Varyings);
        ask(
            builder,
            own::OUTPUT_ADDRESS,
            buffer,
            &[place],
            true,
            Width::W64,
        )
    }

    fn hand_on(builder: &mut Builder, handed: Handed, address: Value, values: &[Value]) {
        let mut arguments = alloc::vec![address];
        arguments.extend(values);
        builder.effect(Kind::Own(Box::new(Own {
            number: own::HAND_ON,
            detail: handed.detail(),
            arguments,
            is_effect: true,
            differs: false,
            is_shared: false,
        })));
    }

    fn position(&self, builder: &mut Builder, axis: u8) -> Value {
        const W: u8 = 3;
        let known = self.outputs.get(&(slot::POSITION, axis));
        known.copied().unwrap_or_else(|| {
            let missing = if axis == W { 1.0 } else { 0.0 };
            builder.float(missing, Width::W32)
        })
    }

    /// The place on the screen, and one over w.
    fn write_position(&mut self, builder: &mut Builder) {
        let address = self.address(builder, Part::Position);
        let w = self.position(builder, 3);
        let over_w = builder.alu(Alu::FReciprocal, &[w]);
        let mut words: Vec<Value> = (0..3)
            .map(|axis| {
                let place = self.position(builder, axis);
                let place = builder.fmul(place, over_w);
                let scale = self.prepared.user(builder, UserData::ViewportScale(axis));
                let offset = self.prepared.user(builder, UserData::ViewportOffset(axis));
                let place = builder.fmul(place, scale);
                builder.fadd(place, offset)
            })
            .collect();
        words.push(over_w);
        let handed = Handed {
            is_varying: false,
            offset: 0,
        };
        Self::hand_on(builder, handed, address, &words);
    }

    /// The point's size as a half, the layer as the byte after it and the primitive's number as
    /// the word after them.
    fn write_attributes(&mut self, builder: &mut Builder) {
        let address = self.address(builder, Part::Attributes);
        for (slot, offset, to) in [
            (slot::POINT_SIZE, 0, Some((Alu::FToF, Width::W16))),
            (slot::LAYER, 2, Some((Alu::UToU, Width::W8))),
            (slot::PRIMITIVE_ID, 4, None),
        ] {
            let Some(&value) = self.outputs.get(&(slot, 0)) else {
                continue;
            };
            let value = match to {
                Some((alu, width)) => builder.alu_to(alu, &[value], width),
                None => value,
            };
            let handed = Handed {
                is_varying: false,
                offset,
            };
            Self::hand_on(builder, handed, address, &[value]);
        }
    }

    fn write_varyings(&mut self, builder: &mut Builder) {
        const SLOT_BYTES: u32 = 16;
        let address = self.address(builder, Part::Varyings);
        for (offset, linked) in (0..)
            .step_by(SLOT_BYTES as usize)
            .zip(self.options.varyings)
        {
            let known = (0..4).map(|component| self.outputs.get(&(linked.slot, component)));
            let known: Vec<Option<Value>> = known.map(|value| value.copied()).collect();
            let Some(last) = known.iter().rposition(Option::is_some) else {
                continue;
            };
            let values: Vec<Value> = known[..=last]
                .iter()
                .map(|value| {
                    let value = value.unwrap_or_else(|| builder.integer(0));
                    match linked.is_linear {
                        true => {
                            let w = self.position(builder, 3);
                            builder.fmul(value, w)
                        }
                        false => value,
                    }
                })
                .collect();
            let handed = Handed {
                is_varying: true,
                offset,
            };
            Self::hand_on(builder, handed, address, &values);
        }
    }
}
