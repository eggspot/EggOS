//! Writes a shader with what NVIDIA's hardware hands it and the arithmetic its texture unit
//! leaves to the shader, still in the shared form.

use super::instruction::{Spot, pixel};
use super::{CompileError, LANES, NvidiaOptions, UserData};
use crate::builder::Builder;
use crate::ir::{
    Access, Alu, Dimension, Few, ImageAccess, Interpolation, Kind, Level, Resource, Sample, Shader,
    Slot, Space, Stage, SystemValue, Value, Varying, Width, slot,
};
use crate::passes::SAMPLE_PLACES;
use crate::passes::hardware::{
    self, Hardware, POINT_COORDINATE, Way, ask, ask_several, is_of_other_stages, keep_least_level,
    level_of,
};
use alloc::collections::BTreeSet;
use alloc::vec::Vec;

/// What an operation of this back end's own does, by its number.
pub(super) mod own {
    /// The driver's word with the number in the detail.
    pub(in super::super) const USER: u16 = 0;
    /// The hardware's register with the number in the detail.
    pub(in super::super) const SYSTEM: u16 = 1;
    /// The attribute at the address in the detail, across the primitive.
    pub(in super::super) const INTERPOLATE: u16 = 2;
    /// The same this far from the pixel's centre.
    pub(in super::super) const INTERPOLATE_AT: u16 = 3;
    /// A product rounded to zero.
    pub(in super::super) const MULTIPLY_TO_ZERO: u16 = 4;
    /// The attribute at one vertex.
    pub(in super::super) const AT_VERTEX: u16 = 5;
    /// Words of a vertex from the address in the detail on.
    pub(in super::super) const ATTRIBUTE: u16 = 6;
    /// What the hardware knows of the pixel.
    pub(in super::super) const PIXEL: u16 = 7;
    /// How many samples an image has, and where one is.
    pub(in super::super) const SAMPLE_COUNT: u16 = 8;
    pub(in super::super) const SAMPLE_PLACE: u16 = 9;
}

/// The numbers of the hardware's registers.
pub(super) mod system {
    pub(in super::super) const LANE: u8 = 0x00;
    pub(in super::super) const IS_HELPER: u8 = 0x13;
    pub(in super::super) const LOCAL_ID: u8 = 0x21;
    pub(in super::super) const WORKGROUP_ID: u8 = 0x25;
    pub(in super::super) const LANES_BEFORE: u8 = 0x39;
    pub(in super::super) const SHADING_RATE: u8 = 0x84;
}

/// Where the hardware's own attributes are.
pub(super) mod address {
    pub(in super::super) const SHADING_RATE: u16 = 0x05C;
    pub(in super::super) const PRIMITIVE_ID: u16 = 0x060;
    pub(in super::super) const LAYER: u16 = 0x064;
    pub(in super::super) const VIEWPORT: u16 = 0x068;
    pub(in super::super) const POINT_SIZE: u16 = 0x06C;
    pub(in super::super) const POSITION: u16 = 0x070;
    pub(in super::super) const OVER_W: u16 = 0x07C;
    pub(in super::super) const GENERIC: u16 = 0x080;
    pub(in super::super) const DISTANCES: u16 = 0x2C0;
    pub(in super::super) const POINT_COORDINATE: u16 = 0x2E0;
    pub(in super::super) const INSTANCE: u16 = 0x2F8;
    pub(in super::super) const VERTEX: u16 = 0x2FC;
    pub(in super::super) const WEIGHTS_LINEAR: u16 = 0x3A8;
    pub(in super::super) const WEIGHTS: u16 = 0x3B4;
    pub(in super::super) const IS_FRONT: u16 = 0x3FC;
}

const SPOT_AT: u32 = 16;
const IS_CONSTANT: u32 = 1 << 18;

/// The address, place in the pixel and kind of input an operation's detail names.
pub(super) const fn input_of(detail: u32) -> (u16, Spot, bool) {
    let spot = match detail >> SPOT_AT & 3 {
        0 => Spot::Centre,
        1 => Spot::Centroid,
        _ => Spot::Offset,
    };
    (detail as u16, spot, detail & IS_CONSTANT != 0)
}

/// Where the hardware keeps a component a shader hands to the next stage, if it has a place.
/// Clip distances are counted up from the first distance, cull distances down from the last.
pub const fn input_address(slot: Slot, component: u8) -> Option<u16> {
    const GENERIC_SLOTS: Slot = 32;
    const DISTANCES: u16 = 8;
    let within = component as u16 * 4;
    Some(match slot {
        0..GENERIC_SLOTS => address::GENERIC + slot * 16 + within,
        slot::POSITION => address::POSITION + within,
        slot::POINT_SIZE => address::POINT_SIZE,
        slot::LAYER => address::LAYER,
        slot::VIEWPORT => address::VIEWPORT,
        slot::PRIMITIVE_ID => address::PRIMITIVE_ID,
        slot::SHADING_RATE => address::SHADING_RATE,
        POINT_COORDINATE => address::POINT_COORDINATE + within,
        _ if slot == slot::CLIP_DISTANCE || slot == slot::CLIP_DISTANCE + 1 => {
            address::DISTANCES + (slot - slot::CLIP_DISTANCE) * 16 + within
        }
        _ if slot == slot::CULL_DISTANCE || slot == slot::CULL_DISTANCE + 1 => {
            let number = (slot - slot::CULL_DISTANCE) * 4 + component as u16;
            address::DISTANCES + (DISTANCES - 1 - number) * 4
        }
        _ => return None,
    })
}

/// What a shader needs around it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Prepared {
    pub user_data: Vec<UserData>,
    /// The addresses of the inputs that go straight across the screen.
    pub linear: BTreeSet<u32>,
}

struct NvidiaHardware<'a> {
    options: &'a NvidiaOptions<'a>,
    stage: Stage,
    is_by_sample: bool,
    workgroup: [u32; 3],
    inputs: Vec<Varying>,
    prepared: Prepared,
    error: Option<CompileError>,
}

/// Rewrites `shader` for what the hardware hands it.
pub(super) fn prepare(
    shader: &mut Shader,
    options: &NvidiaOptions<'_>,
) -> Result<Prepared, CompileError> {
    let mut hardware = NvidiaHardware {
        options,
        stage: shader.stage,
        is_by_sample: shader.execution.per_sample,
        workgroup: shader.execution.workgroup,
        inputs: shader.inputs.clone(),
        prepared: Prepared::default(),
        error: None,
    };
    hardware::prepare(shader, &mut hardware);
    match hardware.error {
        Some(error) => Err(error),
        None => Ok(hardware.prepared),
    }
}

fn system(builder: &mut Builder, number: u8) -> Value {
    ask(builder, own::SYSTEM, number.into(), &[], true, Width::W32)
}

fn attribute(builder: &mut Builder, address: u16) -> Value {
    ask(
        builder,
        own::ATTRIBUTE,
        address.into(),
        &[],
        true,
        Width::W32,
    )
}

fn constant_input(builder: &mut Builder, address: u16) -> Value {
    let detail = u32::from(address) | IS_CONSTANT;
    ask(builder, own::INTERPOLATE, detail, &[], true, Width::W32)
}

fn is_nonzero(builder: &mut Builder, word: Value) -> Value {
    let zero = builder.integer(0);
    builder.alu(Alu::INotEqual, &[word, zero])
}

impl NvidiaHardware<'_> {
    fn user_place(&mut self, data: UserData) -> u32 {
        let known = &mut self.prepared.user_data;
        let place = known.iter().position(|one| *one == data);
        crate::ir::number(place.unwrap_or_else(|| {
            known.push(data);
            known.len() - 1
        }))
    }

    fn user(&mut self, builder: &mut Builder, data: UserData) -> Value {
        let place = self.user_place(data);
        ask(builder, own::USER, place, &[], false, Width::W32)
    }

    fn refuse(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    fn address(&mut self, slot: Slot, component: u8) -> u16 {
        input_address(slot, component).unwrap_or_else(|| {
            self.refuse("an input the hardware has no place for");
            address::GENERIC
        })
    }

    /// The attribute at `address`, straight across the screen, where the fragment is.
    fn across(&mut self, builder: &mut Builder, address: u16, place: u8) -> Value {
        self.prepared.linear.insert(address.into());
        self.input(builder, address, place)
    }

    fn input(&self, builder: &mut Builder, address: u16, place: u8) -> Value {
        let is_moved = place > 0 || self.is_by_sample;
        let detail = u32::from(address) | u32::from(is_moved) << SPOT_AT;
        ask(builder, own::INTERPOLATE, detail, &[], true, Width::W32)
    }

    /// What was divided by w multiplied by it again.
    fn times_w(builder: &mut Builder, value: Value, over_w: Value) -> Value {
        let w = builder.alu(Alu::FReciprocal, &[over_w]);
        ask(
            builder,
            own::MULTIPLY_TO_ZERO,
            0,
            &[value, w],
            true,
            Width::W32,
        )
    }

    fn in_perspective(&self, builder: &mut Builder, address: u16, place: u8) -> Value {
        let value = self.input(builder, address, place);
        let over_w = self.input(builder, address::OVER_W, place);
        Self::times_w(builder, value, over_w)
    }

    fn sample_number(builder: &mut Builder) -> Value {
        let kind = pixel::SAMPLE.into();
        ask(builder, own::PIXEL, kind, &[], true, Width::W32)
    }

    /// Where the invocation is in its pixel, along one axis.
    fn within_pixel(&self, builder: &mut Builder, axis: u8) -> Value {
        const SIXTEENTHS: f64 = 16.0;
        if !self.is_by_sample || self.options.samples <= 1 {
            return builder.float(0.5, Width::W32);
        }
        let order = self.options.samples.trailing_zeros() as usize;
        let places: Vec<Value> = SAMPLE_PLACES[order.min(SAMPLE_PLACES.len() - 1)]
            .iter()
            .map(|place| {
                let at = f64::from(place[usize::from(axis)]) / SIXTEENTHS;
                builder.float(at, Width::W32)
            })
            .collect();
        let sample = Self::sample_number(builder);
        crate::formulas::choose(builder, &places, sample)
    }

    fn local_place(&self, builder: &mut Builder, axis: u8) -> Value {
        match self.workgroup[usize::from(axis)] {
            1 => builder.integer(0),
            _ => system(builder, system::LOCAL_ID + axis),
        }
    }

    fn local_index(&self, builder: &mut Builder) -> Value {
        let [x, y, z] = [0, 1, 2].map(|axis| self.local_place(builder, axis));
        let rows = builder.imul_constant(z, self.workgroup[1]);
        let rows = builder.iadd(rows, y);
        let before = builder.imul_constant(rows, self.workgroup[0]);
        builder.iadd(before, x)
    }

    /// Whether changes of a place in `sample` must become a level: the texture unit takes them
    /// only for flat images, with nothing compared and no least level.
    fn needs_level(sample: &Sample) -> bool {
        let is_deep = matches!(sample.shape.dimension, Dimension::Three | Dimension::Cube);
        matches!(sample.level, Level::Gradient(..))
            && (is_deep || sample.compare.is_some() || sample.least_level.is_some())
    }

    /// The number of the image in the driver's heap.
    fn image_number(&mut self, builder: &mut Builder, image: Resource) -> Value {
        let Resource::Table { table, offset, .. } = image else {
            self.error = Some(CompileError::NoLayout);
            return builder.integer(0);
        };
        let access = Access {
            constant: true,
            ..Access::default()
        };
        builder.one(
            Kind::Read {
                space: Space::Table(table),
                address: offset,
                alignment: 4,
                access,
            },
            Width::W32,
        )
    }

    /// The texel of a larger image without samples that holds one sample's: its samples lie
    /// side by side in a rectangle for each pixel, in the order of their places.
    fn texel_of_sample(
        &mut self,
        builder: &mut Builder,
        access: &ImageAccess,
        sample: Value,
    ) -> [Value; 2] {
        const TO_CORNER: u32 = 0x0800_0800;
        const FRACTION: u32 = 12;
        const HALF: u32 = 16;
        let image = self.image_number(builder, access.image);
        let count = ask(builder, own::SAMPLE_COUNT, 0, &[image], true, Width::W32);
        let place = ask(
            builder,
            own::SAMPLE_PLACE,
            0,
            &[image, sample],
            true,
            Width::W32,
        );
        let corner = builder.integer(TO_CORNER);
        let place = builder.iadd(place, corner);
        let order = builder.alu(Alu::FindHighest, &[count]);
        let one = builder.integer(1);
        let down = builder.alu(Alu::ShiftRight, &[order, one]);
        let across = builder.alu(Alu::ISub, &[order, down]);
        let fraction = builder.integer(FRACTION);
        let axes = [(across, 0), (down, HALF)].map(|(size, at)| {
            let within = crate::formulas::field(builder, place, at, FRACTION, false);
            let by = builder.alu(Alu::ISub, &[fraction, size]);
            (size, builder.alu(Alu::ShiftRight, &[within, by]))
        });
        let mut moved = [0, 1].map(|axis: usize| {
            let (size, within) = axes[axis];
            let pixel = access.coordinates.as_slice()[axis];
            let first = builder.alu(Alu::ShiftLeft, &[pixel, size]);
            builder.iadd(first, within)
        });
        let is_there = builder.alu(Alu::ULess, &[sample, count]);
        let outside = builder.integer(u32::MAX);
        moved[0] = builder.select(is_there, moved[0], outside);
        moved
    }
}

impl Hardware for NvidiaHardware<'_> {
    fn system(&mut self, builder: &mut Builder, value: SystemValue) -> Option<Value> {
        let is_fragment = self.stage == Stage::Fragment;
        let is_compute = self.stage == Stage::Compute;
        let [x, y, z] = self.workgroup;
        Some(match value {
            SystemValue::VertexIndex => attribute(builder, address::VERTEX),
            SystemValue::InstanceIndex => {
                let instance = attribute(builder, address::INSTANCE);
                let first = self.user(builder, UserData::BaseInstance);
                builder.iadd(instance, first)
            }
            SystemValue::BaseVertex => self.user(builder, UserData::BaseVertex),
            SystemValue::BaseInstance => self.user(builder, UserData::BaseInstance),
            SystemValue::DrawIndex => self.user(builder, UserData::DrawIndex),
            SystemValue::ViewIndex | SystemValue::AttachmentLayer if is_fragment => {
                constant_input(builder, address::LAYER)
            }
            SystemValue::ViewIndex => self.user(builder, UserData::ViewIndex),
            SystemValue::FragmentCoordinate(axis) => {
                self.across(builder, address::POSITION + u16::from(axis) * 4, 0)
            }
            SystemValue::FrontFacing => {
                let word = constant_input(builder, address::IS_FRONT);
                is_nonzero(builder, word)
            }
            SystemValue::SampleId => Self::sample_number(builder),
            SystemValue::SamplePosition(axis) => self.within_pixel(builder, axis),
            SystemValue::SampleMaskIn => {
                let kind = pixel::COVERAGE.into();
                let coverage = ask(builder, own::PIXEL, kind, &[], true, Width::W32);
                if !self.is_by_sample {
                    return Some(coverage);
                }
                let sample = Self::sample_number(builder);
                let one = builder.integer(1);
                let own = builder.alu(Alu::ShiftLeft, &[one, sample]);
                builder.alu(Alu::And, &[coverage, own])
            }
            SystemValue::HelperInvocation => {
                let word = system(builder, system::IS_HELPER);
                is_nonzero(builder, word)
            }
            SystemValue::Barycentric(vertex) => {
                self.in_perspective(builder, address::WEIGHTS + u16::from(vertex) * 4, 0)
            }
            SystemValue::BarycentricLinear(vertex) => {
                let address = address::WEIGHTS_LINEAR + u16::from(vertex) * 4;
                self.across(builder, address, 0)
            }
            SystemValue::ShadingRate => {
                const ACROSS: (u32, u32) = (7, 0xC);
                const DOWN: (u32, u32) = (17, 0x3);
                let word = system(builder, system::SHADING_RATE);
                let [across, down] = [ACROSS, DOWN].map(|(at, bits)| {
                    let [at, bits] = [at, bits].map(|number| builder.integer(number));
                    let moved = builder.alu(Alu::ShiftRight, &[word, at]);
                    builder.alu(Alu::And, &[moved, bits])
                });
                builder.alu(Alu::Or, &[across, down])
            }
            SystemValue::LocalInvocationId(axis) => self.local_place(builder, axis),
            SystemValue::LocalInvocationIndex => self.local_index(builder),
            SystemValue::WorkgroupId(axis) if is_compute => {
                system(builder, system::WORKGROUP_ID + axis)
            }
            SystemValue::WorkgroupCount(axis) => self.user(builder, UserData::WorkgroupCount(axis)),
            SystemValue::SubgroupInvocation => system(builder, system::LANE),
            SystemValue::SubgroupSize => builder.integer(LANES.into()),
            SystemValue::SubgroupId if is_compute => {
                let index = self.local_index(builder);
                let by = builder.integer(LANES.ilog2());
                builder.alu(Alu::ShiftRight, &[index, by])
            }
            SystemValue::SubgroupId => builder.integer(0),
            SystemValue::SubgroupCount if is_compute => {
                builder.integer((x * y * z).div_ceil(LANES.into()))
            }
            SystemValue::SubgroupCount => builder.integer(1),
            _ => return None,
        })
    }

    fn interpolate(&mut self, builder: &mut Builder, slot: Slot, component: u8, way: Way) -> Value {
        let address = self.address(slot, component);
        if way.is_linear || slot == POINT_COORDINATE {
            return self.across(builder, address, way.place);
        }
        self.in_perspective(builder, address, way.place)
    }

    fn plane(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        vertex: u8,
        _is_flat: bool,
    ) -> Value {
        let address = self.address(slot, component);
        let is_at_vertices = self.inputs.iter().any(|varying| {
            let reach = varying.slot..varying.slot + varying.slots.max(1);
            varying.interpolation == Interpolation::PerVertex
                && reach.contains(&slot)
                && varying.components >> component & 1 != 0
        });
        if !is_at_vertices {
            return constant_input(builder, address);
        }
        if slot >= slot::FIRST_BUILT_IN {
            self.refuse("a value of the hardware's own at each vertex");
        }
        let detail = u32::from(address) | u32::from(vertex) << SPOT_AT;
        ask(builder, own::AT_VERTEX, detail, &[], true, Width::W32)
    }

    fn interpolates_at_offsets(&self) -> bool {
        true
    }

    fn interpolate_at(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        offset: [Value; 2],
        is_linear: bool,
    ) -> Value {
        const PARTS: f64 = 4096.0;
        const HALF: u32 = 16;
        let parts = builder.float(PARTS, Width::W32);
        let [x, y] = offset.map(|axis| {
            let scaled = builder.fmul(axis, parts);
            let rounded = builder.alu(Alu::FRoundEven, &[scaled]);
            builder.alu_to(Alu::FToS, &[rounded], Width::W32)
        });
        let [low, by] = [0xFFFF, HALF].map(|number| builder.integer(number));
        let x = builder.alu(Alu::And, &[x, low]);
        let y = builder.alu(Alu::ShiftLeft, &[y, by]);
        let packed = builder.alu(Alu::Or, &[x, y]);
        let mut at = |builder: &mut Builder, address: u16| {
            let detail = u32::from(address) | (Spot::Offset as u32) << SPOT_AT;
            ask(
                builder,
                own::INTERPOLATE_AT,
                detail,
                &[packed],
                true,
                Width::W32,
            )
        };
        let address = self.address(slot, component);
        let value = at(builder, address);
        if is_linear {
            self.prepared.linear.insert(address.into());
            return value;
        }
        let over_w = at(builder, address::OVER_W);
        Self::times_w(builder, value, over_w)
    }

    fn fetch(&mut self, builder: &mut Builder, slot: Slot, count: u8) -> Option<Vec<Value>> {
        const BYTES: u32 = 16;
        let place = self
            .options
            .attributes
            .iter()
            .position(|&attribute| attribute == slot)?;
        let address = u32::from(address::GENERIC) + crate::ir::number(place) * BYTES;
        let widths = alloc::vec![Width::W32; count.min(4).into()];
        Some(ask_several(
            builder,
            own::ATTRIBUTE,
            address,
            &[],
            true,
            &widths,
        ))
    }

    fn constant(&mut self, builder: &mut Builder, _word: u32) -> Value {
        builder.integer(0)
    }

    fn has_inline_constants(&self) -> bool {
        false
    }

    fn note(&mut self, kind: &Kind) {
        let mut tables = Vec::new();
        kind.resources(&mut |resource| match *resource {
            Resource::Table { table, .. } => tables.push(table),
            Resource::Binding { .. } => self.error = Some(CompileError::NoLayout),
            Resource::At(_) => {}
        });
        if let Kind::Read { space, .. } | Kind::Write { space, .. } | Kind::Atomic { space, .. } =
            *kind
        {
            match space {
                Space::Table(table) => tables.push(table),
                Space::Constants => {
                    for is_high in [false, true] {
                        self.user_place(UserData::Constants { is_high });
                    }
                }
                _ => {}
            }
        }
        for table in tables {
            for is_high in [false, true] {
                self.user_place(UserData::Table { table, is_high });
            }
        }
        if is_of_other_stages(kind) {
            self.refuse("a stage written out before");
        }
    }

    fn texel_access(&mut self, builder: &mut Builder, mut access: ImageAccess) -> ImageAccess {
        if !access.shape.multisampled {
            return access;
        }
        let sample = match access.sample.take() {
            Some(sample) => sample,
            None => builder.integer(0),
        };
        let mut place = access.coordinates.as_slice().to_vec();
        let moved = self.texel_of_sample(builder, &access, sample);
        place[..2].copy_from_slice(&moved);
        access.coordinates = Few::new(&place);
        access.shape.multisampled = false;
        access
    }

    fn sample(&mut self, builder: &mut Builder, mut sample: Sample) -> Sample {
        if Self::needs_level(&sample)
            && let Level::Gradient(across, down) = sample.level
        {
            sample.level = Level::Explicit(level_of(builder, &sample, across, down));
        }
        keep_least_level(builder, &mut sample);
        sample
    }
}
