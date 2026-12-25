//! Writes a shader with what Apple's hardware hands it, still in the shared form.

use super::instruction::{MemoryFormat, Spot, special};
use super::outputs::HandedOn;
use super::{AppleOptions, CompileError, LANES, UserData, is_by_sample};
use crate::builder::Builder;
use crate::ir::{
    Alu, Dimension, Kind, Level, Resource, Sample, SampleKind, Shader, Slot, Space, Stage,
    SystemValue, Value, Varying, Width, slot,
};
use crate::passes::hardware::{
    self, Hardware, POINT_COORDINATE, Way, ask, index_in_workgroup, is_of_other_stages,
    keep_least_level, level_of, place_of_sample,
};
use alloc::vec::Vec;

/// What an operation of this back end's own does, by its number.
pub(super) mod own {
    /// The driver's word with the number in the detail.
    pub(in super::super) const USER: u16 = 0;
    /// What the hardware knows by the number in the detail.
    pub(in super::super) const SPECIAL: u16 = 1;
    /// The number of the vertex, or of the instance.
    pub(in super::super) const NUMBERED: u16 = 2;
    /// A component of an input, as [`super::Taken`] says.
    pub(in super::super) const INPUT: u16 = 3;
    /// One of the three coefficients at a register.
    pub(in super::super) const COEFFICIENT: u16 = 4;
    /// A component of the element in the argument, as [`super::Fetched`] says.
    pub(in super::super) const FETCH: u16 = 5;
    /// Hands the argument on at the place in the detail.
    pub(in super::super) const HAND_ON: u16 = 6;
    /// The bit of the sample the shader runs for.
    pub(in super::super) const SAMPLE_BIT: u16 = 8;
    /// Tests the samples in the first argument that are in the second, and gives up the others.
    pub(in super::super) const TEST_SAMPLES: u16 = 9;
    /// Tests the samples in the first argument with a depth, a stencil or both.
    pub(in super::super) const WRITE_DEPTH: u16 = 10;
    pub(in super::super) const WAIT_FOR_PIXELS: u16 = 11;
    /// A component of the target in the detail as it is.
    pub(in super::super) const LOAD_TILE: u16 = 12;
    /// Writes the arguments after the first to a target, for the samples that is.
    pub(in super::super) const STORE_TILE: u16 = 13;
}

/// Marks an [`own::HAND_ON`] as the last.
pub(super) const IS_LAST: u32 = 1 << 8;

const SPOTS: [Spot; 3] = [Spot::Centre, Spot::Sample, Spot::Centroid];

/// How a component of an input is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Taken {
    pub component: u8,
    /// How many of the slot's components the shader takes at all.
    pub count: u8,
    pub spot: Spot,
    /// The first coefficient register.
    pub place: u8,
    /// The coefficient register of one over w, where the input is in perspective.
    pub over: Option<u8>,
}

impl Taken {
    const fn detail(self) -> u32 {
        const IN_PERSPECTIVE: u32 = 1 << 7;
        let over = match self.over {
            Some(over) => IN_PERSPECTIVE | (over as u32) << 16,
            None => 0,
        };
        self.component as u32
            | (self.count as u32) << 2
            | (self.spot as u32) << 5
            | (self.place as u32) << 8
            | over
    }

    pub(super) const fn of(detail: u32) -> Self {
        Self {
            component: detail as u8 & 3,
            count: (detail >> 2) as u8 & 7,
            spot: SPOTS[(detail >> 5) as usize & 3],
            place: (detail >> 8) as u8,
            over: match detail >> 7 & 1 {
                0 => None,
                _ => Some((detail >> 16) as u8),
            },
        }
    }
}

/// Which component of an attribute is taken, and how its element is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fetched {
    pub component: u8,
    pub count: u8,
    pub format: MemoryFormat,
    pub buffer: u8,
}

const FORMATS: [MemoryFormat; 14] = [
    MemoryFormat::Whole8,
    MemoryFormat::Whole16,
    MemoryFormat::Whole32,
    MemoryFormat::Float16,
    MemoryFormat::Unorm8,
    MemoryFormat::Snorm8,
    MemoryFormat::Unorm16,
    MemoryFormat::Snorm16,
    MemoryFormat::Rgb10A2,
    MemoryFormat::Whole32,
    MemoryFormat::Srgba8,
    MemoryFormat::Whole32,
    MemoryFormat::Rg11B10Float,
    MemoryFormat::Rgb9E5,
];

impl Fetched {
    const fn detail(self) -> u32 {
        self.component as u32
            | (self.count as u32) << 2
            | (self.format as u32) << 5
            | (self.buffer as u32) << 9
    }

    pub(super) const fn of(detail: u32) -> Self {
        Self {
            component: detail as u8 & 3,
            count: (detail >> 2) as u8 & 7,
            format: FORMATS[(detail >> 5) as usize & 15],
            buffer: (detail >> 9) as u8,
        }
    }
}

/// What the numbers of an attribute mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttributeKind {
    Float,
    /// From zero, or from minus one, to one.
    Normalised {
        is_signed: bool,
    },
    Whole {
        is_signed: bool,
    },
    /// Whole numbers that the shader takes as floats.
    Scaled {
        is_signed: bool,
    },
}

/// How wide the numbers of an attribute are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttributeLayout {
    Eight,
    Sixteen,
    ThirtyTwo,
    /// Three of ten bits and one of two in a word.
    Tens,
    /// Floats of eleven, eleven and ten bits in a word.
    Elevens,
}

impl AttributeLayout {
    const fn bytes(self) -> u32 {
        match self {
            Self::Eight => 1,
            Self::Sixteen => 2,
            Self::ThirtyTwo | Self::Tens | Self::Elevens => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AttributeFormat {
    pub kind: AttributeKind,
    pub layout: AttributeLayout,
    pub components: u8,
    /// Whether blue comes first.
    pub is_reversed: bool,
}

/// An attribute of a vertex and where it is in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Attribute {
    pub slot: Slot,
    pub format: AttributeFormat,
    pub buffer: u8,
    /// Both in bytes, multiples of a component's.
    pub offset: u32,
    pub stride: u32,
    /// How many instances share an element, or none where each vertex has its own; zero where all
    /// instances share the first.
    pub instances: Option<u32>,
}

/// How a fragment's input comes about from its vertices'.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Interpolated {
    /// Straight across the screen; what the shader divides by w itself is this too.
    Linear,
    /// One vertex's for the whole primitive.
    Flat,
}

/// Coefficient registers side by side: components of a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Coefficient {
    pub slot: Slot,
    pub component: u8,
    pub count: u8,
    pub interpolated: Interpolated,
    /// Whether the hardware sets it up for perspective: the vertices' values over their w.
    pub is_perspective: bool,
}

/// What a shader needs around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Prepared {
    pub user_data: Vec<UserData>,
    pub coefficients: Vec<Coefficient>,
    pub handed: Vec<HandedOn>,
    /// How many words a vertex hands on.
    pub words: u8,
    pub tests_samples: bool,
    pub reads_tile: bool,
    is_by_sample: bool,
}

impl Prepared {
    pub(super) fn user(&mut self, builder: &mut Builder, data: UserData) -> Value {
        let known = &mut self.user_data;
        let place = known.iter().position(|one| *one == data);
        let place = place.unwrap_or_else(|| {
            known.push(data);
            known.len() - 1
        });
        let place = crate::ir::number(place);
        ask(builder, own::USER, place, &[], false, Width::W32)
    }

    /// The samples a fragment's operations are for: all, or its own.
    pub(super) fn samples(&self, builder: &mut Builder) -> Value {
        const ALL: u32 = 0xFF;
        match self.is_by_sample {
            true => ask(builder, own::SAMPLE_BIT, 0, &[], true, Width::W32),
            false => builder.integer(ALL),
        }
    }

    fn sample_number(&self, builder: &mut Builder) -> Value {
        match self.is_by_sample {
            true => {
                let bit = self.samples(builder);
                builder.alu(Alu::FindHighest, &[bit])
            }
            false => builder.integer(0),
        }
    }

    /// The first register of what `wanted` asks for.
    fn coefficient(&mut self, wanted: Coefficient) -> u8 {
        let mut place = 0;
        for known in &self.coefficients {
            if *known == wanted {
                return place;
            }
            place += known.count;
        }
        self.coefficients.push(wanted);
        place
    }

    /// The register of the depth, or of one over w.
    fn position_coefficient(&mut self, component: u8) -> u8 {
        self.coefficient(Coefficient {
            slot: slot::POSITION,
            component,
            count: 1,
            interpolated: Interpolated::Linear,
            is_perspective: false,
        })
    }

    fn taken(&mut self, builder: &mut Builder, taken: Taken) -> Value {
        let arguments = match taken.spot {
            Spot::Sample => alloc::vec![self.sample_number(builder)],
            _ => Vec::new(),
        };
        let detail = taken.detail();
        ask(builder, own::INPUT, detail, &arguments, true, Width::W32)
    }

    /// The depth or one over w at the pixel's centre or at the sample.
    pub(super) fn position(&mut self, builder: &mut Builder, component: u8) -> Value {
        let spot = match self.is_by_sample {
            true => Spot::Sample,
            false => Spot::Centre,
        };
        let taken = Taken {
            component: 0,
            count: 1,
            spot,
            place: self.position_coefficient(component),
            over: None,
        };
        self.taken(builder, taken)
    }
}

struct AppleHardware<'a> {
    options: &'a AppleOptions<'a>,
    stage: Stage,
    workgroup: [u32; 3],
    inputs: Vec<Varying>,
    prepared: Prepared,
    error: Option<CompileError>,
}

/// Rewrites `shader` for what the hardware hands it.
pub(super) fn prepare(
    shader: &mut Shader,
    options: &AppleOptions<'_>,
) -> Result<Prepared, CompileError> {
    let mut hardware = AppleHardware {
        options,
        stage: shader.stage,
        workgroup: shader.execution.workgroup,
        inputs: shader.inputs.clone(),
        prepared: Prepared {
            user_data: Vec::new(),
            coefficients: Vec::new(),
            handed: Vec::new(),
            words: 0,
            tests_samples: false,
            reads_tile: false,
            is_by_sample: is_by_sample(shader, options),
        },
        error: None,
    };
    hardware::prepare(shader, &mut hardware);
    match hardware.error {
        Some(error) => Err(error),
        None => Ok(hardware.prepared),
    }
}

fn known_to_hardware(builder: &mut Builder, number: u8) -> Value {
    let is_same_for_all = matches!(number, special::WORKGROUP..=special::LAYER);
    ask(
        builder,
        own::SPECIAL,
        number.into(),
        &[],
        !is_same_for_all,
        Width::W32,
    )
}

impl AppleHardware<'_> {
    fn refuse(&mut self, what: &'static str) {
        self.error.get_or_insert(CompileError::Unsupported(what));
    }

    /// How many components of a slot the shader has, from the first on.
    fn components_of(&self, slot: Slot) -> u8 {
        self.inputs
            .iter()
            .filter(|varying| {
                let reach = varying.slot..varying.slot + varying.slots.max(1);
                reach.contains(&slot)
            })
            .map(|varying| (u8::BITS - varying.components.leading_zeros()) as u8)
            .max()
            .unwrap_or(1)
    }

    /// Where the coefficients of a slot are, and how many components it has.
    fn place_of(
        &mut self,
        (slot, component): (Slot, u8),
        interpolated: Interpolated,
        is_perspective: bool,
    ) -> (u8, u8) {
        let count = match slot {
            POINT_COORDINATE => 2,
            _ => self.components_of(slot).max(component + 1),
        };
        let place = self.prepared.coefficient(Coefficient {
            slot,
            component: 0,
            count,
            interpolated,
            is_perspective,
        });
        (place, count)
    }

    fn number(builder: &mut Builder, is_instance: bool) -> Value {
        let detail = u32::from(is_instance);
        ask(builder, own::NUMBERED, detail, &[], true, Width::W32)
    }

    fn is_zero(builder: &mut Builder, word: Value) -> Value {
        let zero = builder.integer(0);
        builder.alu(Alu::IEqual, &[word, zero])
    }

    fn place_in_pixel(&mut self, builder: &mut Builder, axis: u8) -> Value {
        if !self.prepared.is_by_sample {
            return builder.float(0.5, Width::W32);
        }
        let sample = self.prepared.sample_number(builder);
        place_of_sample(builder, self.options.samples, sample, axis)
    }

    fn local_place(&mut self, builder: &mut Builder, axis: u8) -> Value {
        match self.workgroup[usize::from(axis)] {
            1 => builder.integer(0),
            _ => known_to_hardware(builder, special::LOCAL_PLACE + axis),
        }
    }

    fn local_index(&mut self, builder: &mut Builder) -> Value {
        let place = [0, 1, 2].map(|axis| self.local_place(builder, axis));
        match place.iter().any(|&axis| builder.known(axis).is_none()) {
            true => known_to_hardware(builder, special::LOCAL_INDEX),
            false => index_in_workgroup(builder, place, self.workgroup),
        }
    }

    /// The three coefficients of a component: how it changes across and down, and what it is at
    /// the corner of the tile.
    fn coefficients(builder: &mut Builder, place: u8) -> [Value; 3] {
        [0, 1, 2].map(|which| {
            let detail = which | u32::from(place) << 2;
            ask(builder, own::COEFFICIENT, detail, &[], true, Width::W32)
        })
    }

    /// An input at a place in the tile. Where the changes are no numbers, it is the same all
    /// over.
    fn at_place(builder: &mut Builder, place: u8, [x, y]: [Value; 2]) -> Value {
        const EXPONENT_AT: u32 = 23;
        const EXPONENT_BITS: u32 = 8;
        const NORMAL_EXPONENTS: u32 = 254;
        let [across, down, corner] = Self::coefficients(builder, place);
        let value = builder.fmul(y, down);
        let value = builder.fadd(value, corner);
        let along = builder.fmul(x, across);
        let value = builder.fadd(along, value);
        let exponent = crate::formulas::field(builder, across, EXPONENT_AT, EXPONENT_BITS, false);
        let from_one = builder.iadd_constant(exponent, u32::MAX);
        let limit = builder.integer(NORMAL_EXPONENTS);
        let is_normal = builder.alu(Alu::ULess, &[from_one, limit]);
        let one = builder.integer(1);
        let lowest = builder.alu(Alu::And, &[across, one]);
        let is_even = Self::is_zero(builder, lowest);
        let is_valid = builder.alu(Alu::Or, &[is_normal, is_even]);
        builder.select(is_valid, value, corner)
    }

    /// Which element of its buffer an attribute is in.
    fn element_of(&mut self, builder: &mut Builder, place: u8, attribute: &Attribute) -> Value {
        let element = match attribute.instances {
            None => Self::number(builder, false),
            Some(0) => self.prepared.user(builder, UserData::BaseInstance),
            Some(instances) => {
                let number = Self::number(builder, true);
                let number = match instances {
                    1 => number,
                    _ => {
                        let instances = builder.integer(instances);
                        builder.alu(Alu::UDiv, &[number, instances])
                    }
                };
                let first = self.prepared.user(builder, UserData::BaseInstance);
                builder.iadd(number, first)
            }
        };
        let last = self.prepared.user(builder, UserData::LastElement(place));
        builder.alu(Alu::UMin, &[element, last])
    }
}

/// How the hardware loads an attribute, and how many numbers that gives; none where the shader
/// takes the bits apart itself.
const fn loaded_as(format: AttributeFormat) -> Option<MemoryFormat> {
    let is_signed = match format.kind {
        AttributeKind::Float => false,
        AttributeKind::Normalised { is_signed }
        | AttributeKind::Whole { is_signed }
        | AttributeKind::Scaled { is_signed } => is_signed,
    };
    Some(match (format.layout, format.kind, is_signed) {
        (AttributeLayout::Elevens, ..) => MemoryFormat::Rg11B10Float,
        (AttributeLayout::Tens, AttributeKind::Normalised { .. }, false) => MemoryFormat::Rgb10A2,
        (AttributeLayout::Tens, ..) => return None,
        (AttributeLayout::Eight, AttributeKind::Normalised { .. }, false) => MemoryFormat::Unorm8,
        (AttributeLayout::Eight, AttributeKind::Normalised { .. }, true) => MemoryFormat::Snorm8,
        (AttributeLayout::Eight, ..) => MemoryFormat::Whole8,
        (AttributeLayout::Sixteen, AttributeKind::Normalised { .. }, false) => {
            MemoryFormat::Unorm16
        }
        (AttributeLayout::Sixteen, AttributeKind::Normalised { .. }, true) => MemoryFormat::Snorm16,
        (AttributeLayout::Sixteen, AttributeKind::Float, _) => MemoryFormat::Float16,
        (AttributeLayout::Sixteen, ..) => MemoryFormat::Whole16,
        (AttributeLayout::ThirtyTwo, ..) => MemoryFormat::Whole32,
    })
}

/// A number of an attribute as the shader takes it, out of the `bits` it was loaded with.
fn as_taken(builder: &mut Builder, word: Value, kind: AttributeKind, bits: Width) -> Value {
    let (is_signed, is_scaled) = match kind {
        AttributeKind::Whole { is_signed } => (is_signed, false),
        AttributeKind::Scaled { is_signed } => (is_signed, true),
        _ => return word,
    };
    let word = match bits != Width::W32 && is_signed {
        true => {
            let small = builder.alu_to(Alu::UToU, &[word], bits);
            builder.alu_to(Alu::SToS, &[small], Width::W32)
        }
        false => word,
    };
    match (is_scaled, is_signed) {
        (false, _) => word,
        (true, true) => builder.alu_to(Alu::SToF, &[word], Width::W32),
        (true, false) => builder.alu_to(Alu::UToF, &[word], Width::W32),
    }
}

/// The four numbers of a word of ten, ten, ten and two bits.
fn tens(builder: &mut Builder, word: Value, kind: AttributeKind) -> Vec<Value> {
    const PLACES: [(u32, u32); 4] = [(0, 10), (10, 10), (20, 10), (30, 2)];
    let (is_signed, is_normalised, is_whole) = match kind {
        AttributeKind::Float => (false, false, true),
        AttributeKind::Normalised { is_signed } => (is_signed, true, false),
        AttributeKind::Whole { is_signed } => (is_signed, false, true),
        AttributeKind::Scaled { is_signed } => (is_signed, false, false),
    };
    PLACES
        .iter()
        .map(|&(at, bits)| {
            let number = crate::formulas::field(builder, word, at, bits, is_signed);
            if is_whole {
                return number;
            }
            let conversion = if is_signed { Alu::SToF } else { Alu::UToF };
            let float = builder.alu_to(conversion, &[number], Width::W32);
            if !is_normalised {
                return float;
            }
            let most = (1u32 << (bits - u32::from(is_signed))) - 1;
            let scale = builder.float(1.0 / f64::from(most), Width::W32);
            let scaled = builder.fmul(float, scale);
            let least = builder.float(-1.0, Width::W32);
            builder.alu(Alu::FMax, &[scaled, least])
        })
        .collect()
}

impl Hardware for AppleHardware<'_> {
    fn system(&mut self, builder: &mut Builder, value: SystemValue) -> Option<Value> {
        const LOWER_HALF: u32 = 0xFFFF;
        let is_fragment = self.stage == Stage::Fragment;
        let is_compute = self.stage == Stage::Compute;
        let lanes = u32::from(LANES);
        let [x, y, z] = self.workgroup;
        Some(match value {
            SystemValue::VertexIndex => Self::number(builder, false),
            SystemValue::InstanceIndex => {
                let number = Self::number(builder, true);
                let first = self.prepared.user(builder, UserData::BaseInstance);
                builder.iadd(number, first)
            }
            SystemValue::BaseVertex => self.prepared.user(builder, UserData::BaseVertex),
            SystemValue::BaseInstance => self.prepared.user(builder, UserData::BaseInstance),
            SystemValue::DrawIndex => self.prepared.user(builder, UserData::DrawIndex),
            SystemValue::ViewIndex => self.prepared.user(builder, UserData::ViewIndex),
            SystemValue::AttachmentLayer if is_fragment => {
                known_to_hardware(builder, special::LAYER)
            }
            SystemValue::FragmentCoordinate(axis) if axis < 2 => {
                let pixel = known_to_hardware(builder, special::PIXEL + axis);
                let pixel = builder.alu_to(Alu::UToF, &[pixel], Width::W32);
                let place = self.place_in_pixel(builder, axis);
                builder.fadd(pixel, place)
            }
            SystemValue::FragmentCoordinate(component) => {
                self.prepared.position(builder, component)
            }
            SystemValue::FrontFacing => {
                let is_back = known_to_hardware(builder, special::BACK_FACING);
                Self::is_zero(builder, is_back)
            }
            SystemValue::SampleId => self.prepared.sample_number(builder),
            SystemValue::SamplePosition(axis) => self.place_in_pixel(builder, axis),
            SystemValue::SampleMaskIn => {
                let covered = known_to_hardware(builder, special::COVERAGE);
                let samples = match self.prepared.is_by_sample {
                    true => self.prepared.samples(builder),
                    false => builder.integer(LOWER_HALF),
                };
                builder.alu(Alu::And, &[covered, samples])
            }
            SystemValue::HelperInvocation => {
                let is_active = known_to_hardware(builder, special::IS_ACTIVE);
                Self::is_zero(builder, is_active)
            }
            SystemValue::Barycentric(_) | SystemValue::BarycentricLinear(_) => {
                self.refuse("the weights of a primitive's vertices");
                builder.integer(0)
            }
            SystemValue::LocalInvocationId(axis) => self.local_place(builder, axis),
            SystemValue::LocalInvocationIndex => self.local_index(builder),
            SystemValue::WorkgroupId(axis) if is_compute => {
                known_to_hardware(builder, special::WORKGROUP + axis)
            }
            SystemValue::WorkgroupCount(axis) => {
                self.prepared.user(builder, UserData::WorkgroupCount(axis))
            }
            SystemValue::SubgroupInvocation => known_to_hardware(builder, special::LANE),
            SystemValue::SubgroupSize => builder.integer(lanes),
            SystemValue::SubgroupId if is_compute => known_to_hardware(builder, special::SUBGROUP),
            SystemValue::SubgroupId => builder.integer(0),
            SystemValue::SubgroupCount if is_compute => {
                builder.integer((x * y * z).div_ceil(lanes))
            }
            SystemValue::SubgroupCount => builder.integer(1),
            _ => return None,
        })
    }

    fn interpolate(&mut self, builder: &mut Builder, slot: Slot, component: u8, way: Way) -> Value {
        let spot = match way.place {
            1 => Spot::Centroid,
            _ if self.prepared.is_by_sample => Spot::Sample,
            _ => Spot::Centre,
        };
        let is_perspective = !way.is_linear && slot != POINT_COORDINATE;
        let input = (slot, component);
        let (place, count) = self.place_of(input, Interpolated::Linear, is_perspective);
        let over = is_perspective.then(|| self.prepared.position_coefficient(3));
        let taken = Taken {
            component,
            count,
            spot,
            place,
            over,
        };
        self.prepared.taken(builder, taken)
    }

    fn plane(
        &mut self,
        builder: &mut Builder,
        slot: Slot,
        component: u8,
        vertex: u8,
        _is_flat: bool,
    ) -> Value {
        if vertex != 0 {
            self.refuse("an input at each vertex");
        }
        let (place, _) = self.place_of((slot, component), Interpolated::Flat, false);
        Self::coefficients(builder, place + component)[2]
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
        const LAST_IN_TILE: u32 = 31;
        let mut within = |axis: u8| {
            let pixel = known_to_hardware(builder, special::PIXEL + axis);
            let last = builder.integer(LAST_IN_TILE);
            let within = builder.alu(Alu::And, &[pixel, last]);
            let within = builder.alu_to(Alu::UToF, &[within], Width::W32);
            let half = builder.float(0.5, Width::W32);
            let centre = builder.fadd(within, half);
            builder.fadd(centre, offset[usize::from(axis)])
        };
        let at = [within(0), within(1)];
        let input = (slot, component);
        let (place, _) = self.place_of(input, Interpolated::Linear, !is_linear);
        let value = Self::at_place(builder, place + component, at);
        if is_linear {
            return value;
        }
        let over = self.prepared.position_coefficient(3);
        let over_w = Self::at_place(builder, over, at);
        let w = builder.alu(Alu::FReciprocal, &[over_w]);
        builder.fmul(value, w)
    }

    fn fetch(&mut self, builder: &mut Builder, slot: Slot, count: u8) -> Option<Vec<Value>> {
        const COMPONENTS: u8 = 4;
        let mut attributes = self.options.attributes.iter();
        let place = attributes.position(|attribute| attribute.slot == slot)?;
        let attribute = self.options.attributes[place];
        let format = attribute.format;
        let bytes = format.layout.bytes();
        if attribute.stride % bytes != 0 || attribute.offset % bytes != 0 {
            self.refuse("attributes between the places of their numbers");
        }
        let element = self.element_of(builder, place as u8, &attribute);
        let index = builder.imul_constant(element, attribute.stride / bytes);
        let index = builder.iadd_constant(index, attribute.offset / bytes);
        let loaded = loaded_as(format);
        let has_all = matches!(
            format.layout,
            AttributeLayout::Tens | AttributeLayout::Elevens
        );
        let given = if has_all {
            COMPONENTS
        } else {
            format.components
        };
        let given = match format.layout {
            AttributeLayout::Elevens => 3,
            _ => given.clamp(1, COMPONENTS),
        };
        let mut fetch = |builder: &mut Builder, format, component, count| {
            let fetched = Fetched {
                component,
                count,
                format,
                buffer: attribute.buffer,
            };
            let detail = fetched.detail();
            ask(builder, own::FETCH, detail, &[index], true, Width::W32)
        };
        let mut words = match loaded {
            Some(loaded) => (0..given)
                .map(|component| {
                    let word = fetch(builder, loaded, component, given);
                    let bits = match format.layout {
                        AttributeLayout::Eight => Width::W8,
                        AttributeLayout::Sixteen => Width::W16,
                        _ => Width::W32,
                    };
                    as_taken(builder, word, format.kind, bits)
                })
                .collect(),
            None => {
                let word = fetch(builder, MemoryFormat::Whole32, 0, 1);
                tens(builder, word, format.kind)
            }
        };
        if format.is_reversed && words.len() > 2 {
            words.swap(0, 2);
        }
        words.truncate(count.clamp(1, COMPONENTS).into());
        Some(words)
    }

    fn constant(&mut self, builder: &mut Builder, _word: u32) -> Value {
        builder.integer(0)
    }

    fn has_inline_constants(&self) -> bool {
        false
    }

    fn note(&mut self, kind: &Kind) {
        let mut has_place = true;
        kind.resources(&mut |resource| has_place &= !matches!(resource, Resource::Binding { .. }));
        if let Kind::Read { space, .. } | Kind::Write { space, .. } | Kind::Atomic { space, .. } =
            kind
        {
            has_place &= !matches!(space, Space::Buffer(_));
        }
        if !has_place {
            self.error = Some(CompileError::NoLayout);
        }
        if is_of_other_stages(kind) {
            self.refuse("a stage written out before");
        }
    }

    fn sample(&mut self, builder: &mut Builder, mut sample: Sample) -> Sample {
        if let Level::Gradient(across, down) = sample.level
            && sample.shape.dimension == Dimension::Cube
        {
            sample.level = Level::Explicit(level_of(builder, &sample, across, down));
        }
        let is_filter = sample.kind == SampleKind::Filter;
        if is_filter && matches!(sample.level, Level::Explicit(_) | Level::Base) {
            keep_least_level(builder, &mut sample);
        }
        sample
    }
}
