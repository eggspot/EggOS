//! What a shader has from the stage it is: inputs, outputs and built-in values, and the
//! instructions only some stages have.

use super::memory::{Place, Slots};
use super::module::{Id, Instruction, decoration};
use super::types::Type;
use super::{Error, Meaning, Translator, groups};
use crate::builder::Builder;
use crate::ir::{
    Alu, Capture, Derivative, HitProperty, Interpolation, Kind, RayQuery, Resource, Sampling, Slot,
    Stage, SystemValue, TraceRay, Value, Varying, Width, slot,
};
use alloc::boxed::Box;
use alloc::vec::Vec;

pub(super) const WORKGROUP_SIZE: u32 = 25;
/// The most slots one variable may take: the program's own ones.
pub(super) const MOST_SLOTS: u32 = slot::FIRST_BUILT_IN as u32;

/// The slot of the program's own location `location`.
pub(super) fn program_slot(location: u32, is_patch: bool) -> Result<Slot, Error> {
    let first = match is_patch {
        true => slot::FIRST_PATCH,
        false => 0,
    };
    match u16::try_from(location) {
        Ok(location) if location < slot::FIRST_BUILT_IN => Ok(first + location),
        _ => Err(Error::Malformed),
    }
}

/// How the components of a variable are declared.
#[derive(Debug, Clone, Copy)]
struct Marks {
    interpolation: Interpolation,
    sampling: Sampling,
    per_primitive: bool,
    capture: Option<CaptureMarks>,
}

#[derive(Debug, Clone, Copy)]
struct CaptureMarks {
    buffer: u8,
    stream: u8,
    offset: Option<u32>,
}

/// The slot a built-in is passed in, and whether an array of it is packed.
fn built_in_slot(number: u32, is_output: bool) -> Option<(Slot, bool)> {
    Some(match number {
        0 => (slot::POSITION, false),
        1 => (slot::POINT_SIZE, false),
        3 => (slot::CLIP_DISTANCE, true),
        4 => (slot::CULL_DISTANCE, true),
        7 if is_output => (slot::PRIMITIVE_ID, false),
        9 => (slot::LAYER, false),
        10 => (slot::VIEWPORT, false),
        11 => (slot::TESS_LEVEL_OUTER, true),
        12 => (slot::TESS_LEVEL_INNER, true),
        20 if is_output => (slot::SAMPLE_MASK, true),
        22 => (slot::FRAGMENT_DEPTH, false),
        4432 => (slot::SHADING_RATE, false),
        5014 => (slot::FRAGMENT_STENCIL, false),
        5294..=5296 => (slot::PRIMITIVE_INDICES, false),
        5299 => (slot::CULL_PRIMITIVE, false),
        _ => return None,
    })
}

impl Translator<'_> {
    fn is_ray_stage(&self) -> bool {
        matches!(
            self.stage,
            Stage::Intersection | Stage::AnyHit | Stage::ClosestHit | Stage::Miss
        )
    }

    /// Where the built-in `number` is.
    pub(super) fn built_in(
        &self,
        builder: &mut Builder,
        number: u32,
        is_output: bool,
        vertex: Option<Value>,
    ) -> Result<Place, Error> {
        if let Some((slot, is_packed)) = built_in_slot(number, is_output) {
            return Ok(Place::Slots(Slots {
                is_output,
                slot,
                component: 0,
                index: None,
                vertex,
                is_arrayed: false,
                is_packed,
                pick: None,
            }));
        }
        match is_output {
            true => Err(Error::Unsupported(number)),
            false => Ok(Place::System {
                number,
                leaf: builder.integer(0),
            }),
        }
    }

    /// Where an input or output variable is; the entry point's own are declared.
    pub(super) fn interface(
        &mut self,
        builder: &mut Builder,
        id: Id,
        to: Id,
        is_output: bool,
    ) -> Result<Place, Error> {
        let module = self.module;
        let has = |kind: u32| module.has(id, None, kind);
        let is_patch = has(decoration::PATCH);
        let is_per_vertex = has(decoration::PER_VERTEX);
        let number = module.number(id, None, decoration::BUILT_IN);
        let is_arrayed = match number {
            Some(number) => {
                let is_of_a_vertex = matches!(number, 0 | 1 | 3 | 4) && !is_patch;
                match self.stage {
                    Stage::Mesh => is_output,
                    _ => is_of_a_vertex && self.is_arrayed(is_output),
                }
            }
            None => !is_patch && self.is_arrayed(is_output) || is_per_vertex,
        };
        let mut place = match number {
            Some(number) => self.built_in(builder, number, is_output, None)?,
            None => {
                let location = module.number(id, None, decoration::LOCATION).unwrap_or(0);
                let is_second = is_output
                    && self.stage == Stage::Fragment
                    && module.number(id, None, decoration::INDEX) == Some(1);
                Place::Slots(Slots {
                    is_output,
                    slot: match is_second {
                        true => slot::SECOND_COLOUR,
                        false => program_slot(location, is_patch)?,
                    },
                    component: module
                        .number(id, None, decoration::COMPONENT)
                        .unwrap_or(0)
                        .min(3),
                    index: None,
                    vertex: None,
                    is_arrayed,
                    is_packed: false,
                    pick: None,
                })
            }
        };
        if let Place::Slots(slots) = &mut place {
            slots.is_arrayed = is_arrayed;
        }
        if !module.interface.contains(&id) {
            return Ok(place);
        }
        if matches!(number, Some(18 | 19)) || !is_output && has(decoration::SAMPLE) {
            builder.shader_mut().execution.per_sample = true;
        }
        if let Place::Slots(slots) = &place {
            let inner = match is_arrayed {
                true => self.types.part(to, 0)?,
                false => to,
            };
            let mut marks = self.marks(
                id,
                None,
                Marks {
                    interpolation: Interpolation::Smooth,
                    sampling: Sampling::Centre,
                    per_primitive: false,
                    capture: None,
                },
            );
            if is_per_vertex {
                marks.interpolation = Interpolation::PerVertex;
            }
            self.capture_stride(builder, id, None);
            let mut declared = Vec::new();
            self.declare(builder, inner, *slots, marks, &mut declared)?;
            let shader = builder.shader_mut();
            match is_output {
                true => shader.outputs.extend(declared),
                false => shader.inputs.extend(declared),
            }
        }
        Ok(place)
    }

    fn capture_stride(&self, builder: &mut Builder, id: Id, member: Option<u32>) {
        let buffer = self.module.number(id, member, decoration::CAPTURE_BUFFER);
        let stride = self.module.number(id, member, decoration::CAPTURE_STRIDE);
        if let (Some(buffer), Some(stride)) = (buffer, stride) {
            let strides = &mut builder.shader_mut().capture_strides;
            if let Some(place) = strides.get_mut(buffer as usize) {
                *place = stride;
            }
        }
    }

    /// What the decorations of a variable or a member add to `outer`.
    fn marks(&self, id: Id, member: Option<u32>, outer: Marks) -> Marks {
        let has = |kind: u32| self.module.has(id, member, kind);
        let number = |kind: u32| self.module.number(id, member, kind);
        let interpolation = match outer.interpolation {
            _ if has(decoration::FLAT) => Interpolation::Flat,
            _ if has(decoration::NO_PERSPECTIVE) => Interpolation::Linear,
            interpolation => interpolation,
        };
        let sampling = match outer.sampling {
            _ if has(decoration::SAMPLE) => Sampling::Sample,
            _ if has(decoration::CENTROID) => Sampling::Centroid,
            sampling => sampling,
        };
        let buffer = number(decoration::CAPTURE_BUFFER)
            .and_then(|buffer| u8::try_from(buffer).ok())
            .filter(|&buffer| buffer < 4);
        let stream = number(decoration::STREAM).and_then(|stream| u8::try_from(stream).ok());
        let capture = match (buffer, outer.capture) {
            (Some(buffer), _) => Some(CaptureMarks {
                buffer,
                stream: stream.unwrap_or(outer.capture.map_or(0, |outer| outer.stream)),
                offset: number(decoration::OFFSET),
            }),
            (None, Some(outer)) => Some(CaptureMarks {
                offset: number(decoration::OFFSET).or(outer.offset),
                ..outer
            }),
            (None, None) => None,
        };
        Marks {
            interpolation,
            sampling,
            per_primitive: outer.per_primitive || has(decoration::PER_PRIMITIVE),
            capture,
        }
    }

    fn declare(
        &self,
        builder: &mut Builder,
        of: Id,
        at: Slots,
        mut marks: Marks,
        declared: &mut Vec<Varying>,
    ) -> Result<(), Error> {
        match self.types.get(of)? {
            Type::Struct(members) => {
                for (index, member) in (0..).zip(members) {
                    self.capture_stride(builder, of, Some(index));
                    let mut own = self.marks(of, Some(index), marks);
                    let number = self.module.number(of, Some(index), decoration::BUILT_IN);
                    let mut inner = at;
                    match number.map(|number| (number, built_in_slot(number, at.is_output))) {
                        Some((_, Some((slot, is_packed)))) => {
                            inner.slot = slot;
                            inner.component = 0;
                            inner.is_packed = is_packed;
                        }
                        Some((_, None)) => continue,
                        None => {
                            inner.slot = self.member_slot(at.slot, of, index)?;
                            inner.component = self
                                .module
                                .number(of, Some(index), decoration::COMPONENT)
                                .unwrap_or(0)
                                .min(3);
                        }
                    }
                    if at.is_output {
                        let is_captured = self.module.has(of, Some(index), decoration::OFFSET);
                        own.capture = own.capture.filter(|_| is_captured);
                    }
                    self.declare(builder, member.of, inner, own, declared)?;
                }
                Ok(())
            }
            Type::Array { .. } | Type::Matrix { .. } => {
                let inner = self.types.part(of, 0)?;
                let each = match at.is_packed {
                    true => 0,
                    false => self.slots(inner)?,
                };
                let count = self.types.parts(of)?;
                self.slots(of)?;
                let first = declared.len();
                for index in 0..count {
                    let mut place = at;
                    place.slot += (index * each) as Slot;
                    if at.is_packed {
                        place.component += index;
                    }
                    self.declare(builder, inner, place, marks, declared)?;
                    if let Some(capture) = &mut marks.capture {
                        capture.offset = match capture.offset {
                            Some(offset) => Some(
                                offset
                                    .checked_add(self.types.bytes(inner, None)?)
                                    .ok_or(Error::Malformed)?,
                            ),
                            None => None,
                        };
                    }
                }
                if !at.is_packed {
                    let end = u32::from(at.slot) + count * each;
                    for varying in &mut declared[first..] {
                        varying.slots = (end - u32::from(varying.slot)) as u16;
                    }
                }
                Ok(())
            }
            _ => self.declare_leaf(builder, of, at, marks, declared),
        }
    }

    fn declare_leaf(
        &self,
        builder: &mut Builder,
        of: Id,
        at: Slots,
        marks: Marks,
        declared: &mut Vec<Varying>,
    ) -> Result<(), Error> {
        let (width, count) = self.types.leaf(of)?.ok_or(Error::Malformed)?;
        let (is_float, is_signed) = self.types.number(of)?;
        let is_double = width == Width::W64;
        let components = count * if is_double { 2 } else { 1 };
        let is_interpolated = is_float && !is_double;
        let mut captured = 0;
        let mut next = at.component;
        while next < at.component + components {
            let slot = at.slot + (next / 4) as Slot;
            let run = (at.component + components - next).min(4 - next % 4);
            let mask = ((1u8 << run) - 1) << (next % 4);
            let varying = Varying {
                slot,
                components: mask,
                slots: 1,
                width: match width {
                    Width::W8 | Width::W16 => width,
                    _ => Width::W32,
                },
                interpolation: match marks.interpolation {
                    Interpolation::PerVertex => Interpolation::PerVertex,
                    interpolation if is_interpolated => interpolation,
                    _ => Interpolation::Flat,
                },
                sampling: marks.sampling,
                signed: is_signed,
                float: is_interpolated,
                per_primitive: marks.per_primitive,
            };
            match declared.iter_mut().find(|before| {
                Varying {
                    components: mask,
                    ..**before
                } == varying
            }) {
                Some(before) => before.components |= mask,
                None => declared.push(varying),
            }
            if let Some(CaptureMarks {
                buffer,
                stream,
                offset: Some(offset),
            }) = marks.capture
            {
                let bytes = varying.width.bytes();
                builder.shader_mut().captures.push(Capture {
                    slot,
                    component: (next % 4) as u8,
                    components: run as u8,
                    buffer,
                    offset: offset
                        .checked_add(captured * bytes)
                        .ok_or(Error::Malformed)?,
                    stream,
                });
            }
            captured += run;
            next += run;
        }
        Ok(())
    }

    /// The scalars of the built-in value `number`.
    pub(super) fn system_values(
        &self,
        builder: &mut Builder,
        number: u32,
    ) -> Result<Vec<Value>, Error> {
        let is_ray = self.is_ray_stage();
        let ray = |property: HitProperty, count: u8| -> Vec<SystemValue> {
            (0..count)
                .map(|component| SystemValue::Ray(property, component))
                .collect()
        };
        let three = |of: fn(u8) -> SystemValue| (0..3).map(of).collect::<Vec<_>>();
        let two = |of: fn(u8) -> SystemValue| (0..2).map(of).collect::<Vec<_>>();
        let wanted = match number {
            5 | 42 => alloc::vec![SystemValue::VertexIndex],
            6 if is_ray => ray(HitProperty::InstanceId, 1),
            6 | 43 => alloc::vec![SystemValue::InstanceIndex],
            7 if is_ray => ray(HitProperty::PrimitiveIndex, 1),
            7 => alloc::vec![SystemValue::PrimitiveId],
            8 => alloc::vec![SystemValue::InvocationId],
            13 => three(SystemValue::TessCoordinate),
            14 => alloc::vec![SystemValue::PatchVertices],
            15 => (0..4).map(SystemValue::FragmentCoordinate).collect(),
            16 => two(SystemValue::PointCoordinate),
            17 => alloc::vec![SystemValue::FrontFacing],
            18 => alloc::vec![SystemValue::SampleId],
            19 => two(SystemValue::SamplePosition),
            20 => alloc::vec![SystemValue::SampleMaskIn],
            23 => alloc::vec![SystemValue::HelperInvocation],
            24 => three(SystemValue::WorkgroupCount),
            WORKGROUP_SIZE => {
                let size = builder.shader().execution.workgroup;
                return Ok(size.map(|count| builder.integer(count)).to_vec());
            }
            26 => three(SystemValue::WorkgroupId),
            27 => three(SystemValue::LocalInvocationId),
            28 => {
                let size = builder.shader().execution.workgroup;
                return Ok((0..3)
                    .zip(size)
                    .map(|(axis, size)| {
                        let group = builder.system(SystemValue::WorkgroupId(axis));
                        let first = builder.imul_constant(group, size);
                        let own = builder.system(SystemValue::LocalInvocationId(axis));
                        builder.iadd(first, own)
                    })
                    .collect());
            }
            29 => alloc::vec![SystemValue::LocalInvocationIndex],
            36 | 37 => alloc::vec![SystemValue::SubgroupSize],
            38 => alloc::vec![SystemValue::SubgroupCount],
            40 => alloc::vec![SystemValue::SubgroupId],
            41 => alloc::vec![SystemValue::SubgroupInvocation],
            4416..=4420 => return Ok(groups::mask(builder, number - 4416)),
            4424 => alloc::vec![SystemValue::BaseVertex],
            4425 => alloc::vec![SystemValue::BaseInstance],
            4426 => alloc::vec![SystemValue::DrawIndex],
            4438 => return Ok(alloc::vec![builder.integer(0)]),
            4440 => alloc::vec![SystemValue::ViewIndex],
            4444 => alloc::vec![SystemValue::ShadingRate],
            5286 => three(SystemValue::Barycentric),
            5287 => three(SystemValue::BarycentricLinear),
            5319 => three(SystemValue::LaunchId),
            5320 => three(SystemValue::LaunchSize),
            5321 => ray(HitProperty::WorldRayOrigin, 3),
            5322 => ray(HitProperty::WorldRayDirection, 3),
            5323 => ray(HitProperty::ObjectRayOrigin, 3),
            5324 => ray(HitProperty::ObjectRayDirection, 3),
            5325 => ray(HitProperty::LeastDistance, 1),
            5326 | 5332 => ray(HitProperty::Distance, 1),
            5327 => ray(HitProperty::InstanceCustomIndex, 1),
            5330 => ray(HitProperty::ObjectToWorld, 12),
            5331 => ray(HitProperty::WorldToObject, 12),
            5333 => ray(HitProperty::Kind, 1),
            5351 => ray(HitProperty::Flags, 1),
            5352 => ray(HitProperty::GeometryIndex, 1),
            _ => return Err(Error::Unsupported(number)),
        };
        Ok(wanted
            .into_iter()
            .map(|value| builder.system(value))
            .collect())
    }

    fn derivative(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let opcode = instruction.opcode;
        let fine = matches!(opcode, 210..=212);
        let changes = |builder: &mut Builder, vertical: bool, value: Value| {
            let kind = Kind::Derivative(Derivative { vertical, fine }, value);
            builder.one(kind, builder.width(value))
        };
        let given = self.values(instruction.word(2)?)?;
        let values: Vec<Value> = given
            .iter()
            .map(|&value| match (opcode - 207) % 3 {
                0 => changes(builder, false, value),
                1 => changes(builder, true, value),
                _ => {
                    let sizes = [false, true].map(|vertical| {
                        let change = changes(builder, vertical, value);
                        builder.alu(Alu::FAbs, &[change])
                    });
                    builder.fadd(sizes[0], sizes[1])
                }
            })
            .collect();
        self.result(builder, instruction, values)
    }

    fn structure_at(&self, id: Id) -> Result<Resource, Error> {
        match self.meaning(id)? {
            Meaning::Structure(resource) => Ok(*resource),
            _ => Err(Error::Malformed),
        }
    }

    /// The origin, least distance, direction and greatest distance from operand `from` on.
    fn ray(&self, instruction: &Instruction<'_>, from: usize) -> Result<[Value; 8], Error> {
        let mut ray = Vec::with_capacity(8);
        for index in from..from + 4 {
            ray.extend_from_slice(&self.values(instruction.word(index)?)?);
        }
        ray.try_into().map_err(|_| Error::Malformed)
    }

    fn query_ray(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let opcode = instruction.opcode;
        let has_result = opcode >= 4477;
        let query = self.query(builder, instruction.word(if has_result { 2 } else { 0 })?)?;
        let step = match opcode {
            4473 => RayQuery::Start {
                query,
                structure: self.structure_at(instruction.word(1)?)?,
                flags: self.single(instruction.word(2)?)?,
                mask: self.single(instruction.word(3)?)?,
                ray: Box::new(self.ray(instruction, 4)?),
            },
            4474 => RayQuery::Terminate { query },
            4475 => RayQuery::GenerateIntersection {
                query,
                distance: self.single(instruction.word(1)?)?,
            },
            4476 => RayQuery::ConfirmTriangle { query },
            4477 => RayQuery::Proceed { query },
            _ => RayQuery::Property {
                query,
                committed: match instruction.operands.get(3) {
                    Some(&which) => self.known(builder, which)? != 0,
                    None => false,
                },
                property: match opcode {
                    4479 => HitProperty::Kind,
                    6016 => HitProperty::LeastDistance,
                    6017 => HitProperty::Flags,
                    6018 => HitProperty::Distance,
                    6019 => HitProperty::InstanceCustomIndex,
                    6020 => HitProperty::InstanceId,
                    6021 => HitProperty::ShaderTableOffset,
                    6022 => HitProperty::GeometryIndex,
                    6023 => HitProperty::PrimitiveIndex,
                    6024 => HitProperty::Barycentrics,
                    6025 => HitProperty::FrontFace,
                    6026 => HitProperty::CandidateOpaque,
                    6027 => HitProperty::ObjectRayDirection,
                    6028 => HitProperty::ObjectRayOrigin,
                    6029 => HitProperty::WorldRayDirection,
                    6030 => HitProperty::WorldRayOrigin,
                    6031 => HitProperty::ObjectToWorld,
                    _ => HitProperty::WorldToObject,
                },
            },
        };
        let kind = Kind::RayQuery(Box::new(step));
        if !has_result {
            builder.effect(kind);
            return Ok(());
        }
        let widths = self.types.scalars(instruction.word(0)?)?;
        let values: Vec<Value> = builder.define(kind, widths).iter().collect();
        self.result(builder, instruction, values)
    }

    /// The instructions only some stages have.
    pub(super) fn event(
        &mut self,
        builder: &mut Builder,
        instruction: &Instruction<'_>,
    ) -> Result<(), Error> {
        let stream = |translator: &Self, builder: &Builder| -> Result<u8, Error> {
            Ok(translator.known(builder, instruction.word(0)?)?.min(3) as u8)
        };
        match instruction.opcode {
            207..=215 => return self.derivative(builder, instruction),
            218 => builder.effect(Kind::EmitVertex { stream: 0 }),
            219 => builder.effect(Kind::EndPrimitive { stream: 0 }),
            220 => {
                let stream = stream(self, builder)?;
                builder.effect(Kind::EmitVertex { stream });
            }
            221 => {
                let stream = stream(self, builder)?;
                builder.effect(Kind::EndPrimitive { stream });
            }
            4445 => {
                let (payload, payload_bytes) = self.payload(builder, instruction.word(10)?)?;
                let number = |index: usize| self.single(instruction.word(index)?);
                let trace = TraceRay {
                    structure: self.structure_at(instruction.word(0)?)?,
                    flags: number(1)?,
                    mask: number(2)?,
                    table_offset: number(3)?,
                    table_stride: number(4)?,
                    miss: number(5)?,
                    ray: self.ray(instruction, 6)?,
                    payload,
                    payload_bytes,
                };
                builder.effect(Kind::TraceRay(Box::new(trace)));
            }
            4446 => {
                let shader = self.single(instruction.word(0)?)?;
                let (data, bytes) = self.payload(builder, instruction.word(1)?)?;
                builder.effect(Kind::CallShader {
                    shader,
                    data,
                    bytes,
                });
            }
            4447 => {
                let address = match *self.values(instruction.word(2)?)? {
                    [address] if builder.width(address) == Width::W64 => address,
                    [low, high] if builder.width(low) == Width::W32 => {
                        builder.alu(Alu::Join, &[low, high])
                    }
                    _ => return Err(Error::Malformed),
                };
                let structure = Meaning::Structure(Resource::At(address));
                return self.mean(instruction.word(1)?, structure);
            }
            4473..=4477 | 4479 | 6016..=6032 => return self.query_ray(builder, instruction),
            5056 => {
                let of = instruction.word(0)?;
                let halves = builder.several(Kind::ShaderClock, Width::W32, 2);
                let values = match self.types.width(of)? {
                    Width::W64 => alloc::vec![builder.alu(Alu::Join, &halves)],
                    _ => halves,
                };
                return self.result(builder, instruction, values);
            }
            5295 => {
                let vertices = self.single(instruction.word(0)?)?;
                let primitives = self.single(instruction.word(1)?)?;
                builder.effect(Kind::SetMeshOutputs {
                    vertices,
                    primitives,
                });
            }
            5334 => {
                let distance = self.single(instruction.word(2)?)?;
                let kind = self.single(instruction.word(3)?)?;
                let is_taken = builder.one(Kind::ReportHit { distance, kind }, Width::Bool);
                return self.result(builder, instruction, [is_taken]);
            }
            5364 | 5365 => builder.effect(Kind::OrderedPart {
                is_start: instruction.opcode == 5364,
            }),
            5380 => builder.effect(Kind::Demote(None)),
            5381 => {
                let is_helper = builder.system(SystemValue::HelperInvocation);
                return self.result(builder, instruction, [is_helper]);
            }
            opcode => return Err(Error::Unsupported(u32::from(opcode))),
        }
        Ok(())
    }
}
