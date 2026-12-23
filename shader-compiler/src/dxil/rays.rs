//! Rays: sending them, asking about them and saying what they hit.

use super::{Dxil, resized};
use crate::bitcode::lower::{Call, Error, Lower, read_memory, scratch, write_memory};
use crate::builder::Builder;
use crate::formulas::choose;
use crate::ir::{
    Access, Alu, HitProperty, Kind, RayQuery, Space, SystemValue, TraceRay, Value, Width,
};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// Which property of its ray a shader asks for, and which component when it has several.
#[derive(Clone, Copy)]
enum Part {
    Only,
    /// Argument 1, or 2 of a query, is the component.
    Component,
    /// The row and the column are arguments.
    Matrix,
}

/// The property a ray tracing shader's operation asks for.
fn own_property(operation: u32) -> Option<(HitProperty, Part)> {
    Some(match operation {
        141 => (HitProperty::InstanceCustomIndex, Part::Only),
        142 => (HitProperty::InstanceId, Part::Only),
        143 => (HitProperty::Kind, Part::Only),
        144 => (HitProperty::Flags, Part::Only),
        147 => (HitProperty::WorldRayOrigin, Part::Component),
        148 => (HitProperty::WorldRayDirection, Part::Component),
        149 => (HitProperty::ObjectRayOrigin, Part::Component),
        150 => (HitProperty::ObjectRayDirection, Part::Component),
        151 => (HitProperty::ObjectToWorld, Part::Matrix),
        152 => (HitProperty::WorldToObject, Part::Matrix),
        153 => (HitProperty::LeastDistance, Part::Only),
        154 => (HitProperty::Distance, Part::Only),
        161 => (HitProperty::PrimitiveIndex, Part::Only),
        213 => (HitProperty::GeometryIndex, Part::Only),
        _ => return None,
    })
}

/// The property of a query's ray an operation asks for, and whether of the committed hit.
fn query_property(operation: u32) -> Option<(HitProperty, bool, Part)> {
    Some(match operation {
        184 => (HitProperty::Kind, true, Part::Only),
        185 => (HitProperty::Kind, false, Part::Only),
        186 => (HitProperty::ObjectToWorld, false, Part::Matrix),
        187 => (HitProperty::WorldToObject, false, Part::Matrix),
        188 => (HitProperty::ObjectToWorld, true, Part::Matrix),
        189 => (HitProperty::WorldToObject, true, Part::Matrix),
        190 => (HitProperty::CandidateOpaque, false, Part::Only),
        191 => (HitProperty::FrontFace, false, Part::Only),
        192 => (HitProperty::FrontFace, true, Part::Only),
        193 => (HitProperty::Barycentrics, false, Part::Component),
        194 => (HitProperty::Barycentrics, true, Part::Component),
        195 => (HitProperty::Flags, false, Part::Only),
        196 => (HitProperty::WorldRayOrigin, false, Part::Component),
        197 => (HitProperty::WorldRayDirection, false, Part::Component),
        198 => (HitProperty::LeastDistance, false, Part::Only),
        199 => (HitProperty::Distance, false, Part::Only),
        200 => (HitProperty::Distance, true, Part::Only),
        201 | 207 => (HitProperty::InstanceId, operation == 207, Part::Only),
        202 | 208 => (
            HitProperty::InstanceCustomIndex,
            operation == 208,
            Part::Only,
        ),
        203 | 209 => (HitProperty::GeometryIndex, operation == 209, Part::Only),
        204 | 210 => (HitProperty::PrimitiveIndex, operation == 210, Part::Only),
        205 | 211 => (
            HitProperty::ObjectRayOrigin,
            operation == 211,
            Part::Component,
        ),
        206 | 212 => (
            HitProperty::ObjectRayDirection,
            operation == 212,
            Part::Component,
        ),
        214 | 215 => (HitProperty::ShaderTableOffset, operation == 215, Part::Only),
        _ => return None,
    })
}

/// How many components a property has.
fn components(property: HitProperty) -> usize {
    match property {
        HitProperty::Barycentrics => 2,
        HitProperty::ObjectRayDirection
        | HitProperty::ObjectRayOrigin
        | HitProperty::WorldRayDirection
        | HitProperty::WorldRayOrigin => 3,
        HitProperty::ObjectToWorld | HitProperty::WorldToObject => 12,
        _ => 1,
    }
}

impl Lower<'_, Dxil<'_>> {
    /// Which component the arguments from `first` on name.
    fn place_of(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        part: Part,
        first: usize,
    ) -> Result<Value, Error> {
        const ROWS: u32 = 3;
        Ok(match part {
            Part::Only => builder.integer(0),
            Part::Component => self.integer(builder, call, first)?,
            Part::Matrix => {
                let row = self.integer(builder, call, first)?;
                let column = self.integer(builder, call, first + 1)?;
                let before = builder.imul_constant(column, ROWS);
                builder.iadd(before, row)
            }
        })
    }

    /// The origin, least distance, direction and greatest distance from argument `first` on.
    fn eight(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        first: usize,
    ) -> Result<[Value; 8], Error> {
        let mut ray = [Value(0); 8];
        for (index, value) in (first..).zip(&mut ray) {
            *value = self.scalar(builder, call, index)?;
        }
        Ok(ray)
    }

    /// Hands what argument `index` points to on to the shader `make` calls, and takes back what
    /// that one leaves there.
    fn with_payload(
        &mut self,
        builder: &mut Builder,
        call: &Call<'_>,
        index: usize,
        make: &dyn Fn(Value, u32) -> Kind,
    ) -> Result<(), Error> {
        let of = self.pointed_type(call, index)?;
        let pointer = self.pointer(builder, Self::argument(call, index)?)?;
        let (size, alignment) = self.layout(of)?;
        let address = match self.language.payloads.get(&of) {
            Some(&first) => builder.integer(first),
            None => {
                let address = scratch(builder, size, alignment)?;
                let first = builder.known(address).unwrap_or(0) as u32;
                self.language.payloads.insert(of, first);
                address
            }
        };
        let places = self.places(of)?;
        let access = Access::default();
        let given = self.load_values(builder, &pointer, of)?;
        write_memory(builder, Space::Scratch, address, access, &places, &given);
        builder.effect(make(address, size));
        let taken = read_memory(builder, Space::Scratch, address, access, &places);
        self.store_values(builder, &pointer, of, &taken)
    }

    pub(super) fn ray(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Vec<Value>, Error> {
        if let Some((property, part)) = own_property(operation) {
            let count = components(property);
            let place = self.place_of(builder, call, part, 1)?;
            let value = match builder.known(place) {
                Some(known) if known < count as u64 => {
                    builder.system(SystemValue::Ray(property, known as u8))
                }
                Some(_) => return Err(Error::Malformed),
                None => {
                    let all: Vec<Value> = (0..count as u8)
                        .map(|component| builder.system(SystemValue::Ray(property, component)))
                        .collect();
                    choose(builder, &all, place)
                }
            };
            let width = self.width(call.result)?;
            let is_float = self.is_float(call.result);
            return Ok(alloc::vec![resized(builder, value, width, is_float, false)]);
        }
        match operation {
            145 | 146 => {
                let axis = match self.fixed(call, 1)? {
                    axis @ 0..=2 => axis as u8,
                    _ => return Err(Error::Malformed),
                };
                let value = match operation {
                    145 => SystemValue::LaunchId(axis),
                    _ => SystemValue::LaunchSize(axis),
                };
                return Ok(alloc::vec![builder.system(value)]);
            }
            155 | 156 => {
                builder.effect(Kind::EndAnyHit {
                    is_hit: operation == 156,
                });
                builder.effect(Kind::Return);
            }
            157 => {
                let structure = self.handle(builder, call, 1)?.resource;
                let mut numbers = [Value(0); 5];
                for (index, number) in (2..).zip(&mut numbers) {
                    *number = self.integer(builder, call, index)?;
                }
                let [flags, mask, table_offset, table_stride, miss] = numbers;
                let ray = self.eight(builder, call, 7)?;
                self.with_payload(builder, call, 15, &|payload, payload_bytes| {
                    Kind::TraceRay(Box::new(TraceRay {
                        structure,
                        flags,
                        mask,
                        table_offset,
                        table_stride,
                        miss,
                        ray,
                        payload,
                        payload_bytes,
                    }))
                })?;
            }
            158 => {
                let distance = self.scalar(builder, call, 1)?;
                let kind = self.integer(builder, call, 2)?;
                let of = self.pointed_type(call, 3)?;
                let from = self.pointer(builder, Self::argument(call, 3)?)?;
                let values = self.load_values(builder, &from, of)?;
                let places = self.places(of)?;
                let address = builder.integer(0);
                let access = Access::default();
                write_memory(
                    builder,
                    Space::HitAttribute,
                    address,
                    access,
                    &places,
                    &values,
                );
                let kind = Kind::ReportHit { distance, kind };
                return Ok(alloc::vec![builder.one(kind, Width::Bool)]);
            }
            159 => {
                let shader = self.integer(builder, call, 1)?;
                self.with_payload(builder, call, 2, &|data, bytes| Kind::CallShader {
                    shader,
                    data,
                    bytes,
                })?;
            }
            _ => return self.query(builder, operation, call),
        }
        Ok(Vec::new())
    }

    fn query(
        &mut self,
        builder: &mut Builder,
        operation: u32,
        call: &Call<'_>,
    ) -> Result<Vec<Value>, Error> {
        if matches!(operation, 178 | 258) {
            let flags = self.fixed(call, 1)?;
            self.language.query_flags.push(flags);
            let queries = &mut builder.shader_mut().ray_queries;
            let number = *queries;
            *queries += 1;
            return Ok(alloc::vec![builder.integer(number)]);
        }
        let query = self.integer(builder, call, 1)?;
        if let Some((property, committed, part)) = query_property(operation) {
            let place = self.place_of(builder, call, part, 2)?;
            let width = match property {
                HitProperty::FrontFace | HitProperty::CandidateOpaque => Width::Bool,
                _ => Width::W32,
            };
            let kind = Kind::RayQuery(Box::new(RayQuery::Property {
                query,
                committed,
                property,
            }));
            let all = builder.several(kind, width, components(property));
            let mut value = choose(builder, &all, place);
            if property == HitProperty::CandidateOpaque {
                value = builder.not(value);
            }
            let width = self.width(call.result)?;
            let is_float = self.is_float(call.result);
            return Ok(alloc::vec![resized(builder, value, width, is_float, false)]);
        }
        let step = match operation {
            179 => {
                let structure = self.handle(builder, call, 2)?.resource;
                let given = self.integer(builder, call, 3)?;
                let mask = self.integer(builder, call, 4)?;
                let ray = Box::new(self.eight(builder, call, 5)?);
                let known: Vec<Value> = self
                    .language
                    .query_flags
                    .iter()
                    .map(|&flags| builder.integer(flags))
                    .collect();
                if known.is_empty() {
                    return Err(Error::Malformed);
                }
                let own = choose(builder, &known, query);
                RayQuery::Start {
                    query,
                    structure,
                    flags: builder.alu(Alu::Or, &[given, own]),
                    mask,
                    ray,
                }
            }
            180 => {
                let kind = Kind::RayQuery(Box::new(RayQuery::Proceed { query }));
                return Ok(alloc::vec![builder.one(kind, Width::Bool)]);
            }
            181 => RayQuery::Terminate { query },
            182 => RayQuery::ConfirmTriangle { query },
            183 => RayQuery::GenerateIntersection {
                query,
                distance: self.scalar(builder, call, 2)?,
            },
            other => return Err(Error::Unsupported(other)),
        };
        builder.effect(Kind::RayQuery(Box::new(step)));
        Ok(Vec::new())
    }
}
