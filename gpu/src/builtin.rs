//! Shaders of our own, for copies that change size, format or samples.

use alloc::boxed::Box;
use alloc::vec::Vec;
use eggos_shader_compiler::builder::Builder;
use eggos_shader_compiler::geometry::given;
use eggos_shader_compiler::ir::{
    Access, Alu, BindingClass, Dimension, Few, ImageShape, InputPlace, Interpolation, Kind, Level,
    Number, Resource, Sample, SampleKind, Shader, Slot, Space, Stage, SystemValue, Value, Varying,
    Width, slot,
};

/// The table that has the entries of our own shaders: the image, then the sampler.
pub(crate) const TABLE: u8 = 14;

/// Where the vertex shader's push constants are: the corners on the target from -1 to 1, the
/// corners on the source, and the source's third number.
pub(crate) const CONSTANT_BYTES: usize = 9 * 4;

/// What a target takes from a shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Written {
    Float,
    Signed,
    Unsigned,
    Depth,
    Stencil,
}

/// How a texel is made of the source's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Taken {
    /// With the sampler, from places between zero and one.
    Sampled,
    /// The texel at a place in texels.
    Fetched,
    /// Of so many samples of the texel at a place.
    Average(u32),
    Least(u32),
    Most(u32),
    /// Sample for sample.
    EachSample,
}

/// A fragment shader of ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Fetching {
    pub written: Written,
    pub taken: Taken,
    /// Across, down, or deep, and whether there are layers; with several samples or not.
    pub dimensions: u8,
    pub is_arrayed: bool,
    pub is_multisampled: bool,
    /// Where the sampler's entry is.
    pub sampler_at: u32,
}

pub(crate) fn push_constant(builder: &mut Builder, place: u32) -> Value {
    let address = builder.integer(place * 4);
    let read = Kind::Read {
        space: Space::PushConstant,
        address,
        alignment: 4,
        access: Access {
            constant: true,
            ..Access::default()
        },
    };
    builder.one(read, Width::W32)
}

pub(crate) fn write(builder: &mut Builder, slot: Slot, values: &[Value]) {
    builder.effect(Kind::WriteOutput {
        slot,
        component: 0,
        index: None,
        vertex: None,
        values: Few::new(values),
    });
}

const PLACE: Slot = 0;

fn place() -> Varying {
    Varying {
        interpolation: Interpolation::Linear,
        ..Varying::float(PLACE, 0b111)
    }
}

/// A rectangle of four vertices as a strip.
pub(crate) fn rectangle() -> Shader {
    let mut shader = Shader::new(Stage::Vertex);
    shader.outputs.push(Varying::float(slot::POSITION, 0xF));
    shader.outputs.push(place());
    let mut builder = Builder::new(shader);
    let vertex = builder.system(SystemValue::VertexIndex);
    let one = builder.integer(1);
    let is_right = builder.alu(Alu::And, &[vertex, one]);
    let is_below = builder.alu(Alu::ShiftRight, &[vertex, one]);
    let sides = [is_right, is_below].map(|side| builder.is_nonzero(side));
    let corner = |builder: &mut Builder, first: u32| {
        [0, 1].map(|axis: u32| {
            let [near, far] = [0, 2].map(|end| push_constant(builder, first + end + axis));
            builder.select(sides[axis as usize], far, near)
        })
    };
    let [x, y] = corner(&mut builder, 0);
    let [u, v] = corner(&mut builder, 4);
    let deep = push_constant(&mut builder, 8);
    let [zero, one] = [0.0, 1.0].map(|number| builder.float(number, Width::W32));
    write(&mut builder, slot::POSITION, &[x, y, zero, one]);
    write(&mut builder, PLACE, &[u, v, deep]);
    builder.finish()
}

impl Fetching {
    fn image(&self, builder: &mut Builder) -> Resource {
        Resource::Table {
            class: BindingClass::Sampled,
            table: TABLE,
            offset: builder.integer(0),
            divergent: false,
        }
    }

    const fn number(&self) -> Number {
        match self.written {
            Written::Float | Written::Depth => Number::Float,
            Written::Signed => Number::Signed,
            Written::Unsigned | Written::Stencil => Number::Unsigned,
        }
    }

    /// The four numbers at a place, of one sample where there are several.
    fn take(&self, builder: &mut Builder, place: &[Value], sample: Option<Value>) -> Vec<Value> {
        let is_sampled = self.taken == Taken::Sampled;
        let sampler = is_sampled.then(|| Resource::Table {
            class: BindingClass::Sampler,
            table: TABLE,
            offset: builder.integer(self.sampler_at),
            divergent: false,
        });
        let first_level = builder.integer(0);
        let own = Sample {
            kind: match is_sampled {
                true => SampleKind::Filter,
                false => SampleKind::Fetch,
            },
            image: self.image(builder),
            sampler,
            shape: ImageShape {
                dimension: match self.dimensions {
                    1 => Dimension::One,
                    2 => Dimension::Two,
                    _ => Dimension::Three,
                },
                arrayed: self.is_arrayed,
                multisampled: self.is_multisampled,
            },
            number: self.number(),
            coordinates: Few::new(place),
            level: match is_sampled || self.is_multisampled {
                true => Level::Base,
                false => Level::Explicit(first_level),
            },
            compare: None,
            offset: Few::EMPTY,
            sample,
            least_level: None,
            residency: false,
        };
        builder.several(Kind::Sample(Box::new(own)), Width::W32, 4)
    }

    pub(crate) fn shader(&self) -> Shader {
        let mut shader = Shader::new(Stage::Fragment);
        shader.inputs.push(place());
        shader.outputs.push(match self.written {
            Written::Float => Varying::float(0, 0xF),
            Written::Signed | Written::Unsigned => Varying {
                float: false,
                signed: self.written == Written::Signed,
                ..Varying::float(0, 0xF)
            },
            Written::Depth => Varying::float(slot::FRAGMENT_DEPTH, 1),
            Written::Stencil => Varying {
                float: false,
                ..Varying::float(slot::FRAGMENT_STENCIL, 1)
            },
        });
        shader.execution.per_sample = self.taken == Taken::EachSample;
        let mut builder = Builder::new(shader);
        let read = Kind::ReadInput {
            slot: PLACE,
            component: 0,
            index: None,
            vertex: None,
            place: InputPlace::Declared,
        };
        let given = builder.several(read, Width::W32, 3);
        let mut place: Vec<Value> = given[..usize::from(self.dimensions.min(2))].to_vec();
        if self.dimensions == 3 || self.is_arrayed {
            place.push(given[2]);
        }
        if self.taken != Taken::Sampled {
            for axis in &mut place {
                *axis = builder.alu_to(Alu::FToS, &[*axis], Width::W32);
            }
        }
        let values = match self.taken {
            Taken::Sampled | Taken::Fetched => {
                let first = self.is_multisampled.then(|| builder.integer(0));
                self.take(&mut builder, &place, first)
            }
            Taken::EachSample => {
                let own = builder.system(SystemValue::SampleId);
                self.take(&mut builder, &place, Some(own))
            }
            Taken::Average(samples) => self.reduce(&mut builder, &place, samples, Alu::FAdd),
            Taken::Least(samples) => self.reduce(&mut builder, &place, samples, Alu::FMin),
            Taken::Most(samples) => self.reduce(&mut builder, &place, samples, Alu::FMax),
        };
        let (slot, count) = match self.written {
            Written::Depth => (slot::FRAGMENT_DEPTH, 1),
            Written::Stencil => (slot::FRAGMENT_STENCIL, 1),
            _ => (0, 4),
        };
        write(&mut builder, slot, &values[..count]);
        builder.finish()
    }

    fn reduce(&self, builder: &mut Builder, place: &[Value], samples: u32, alu: Alu) -> Vec<Value> {
        let alu = match (alu, self.number()) {
            (Alu::FMin, Number::Unsigned) => Alu::UMin,
            (Alu::FMin, Number::Signed) => Alu::SMin,
            (Alu::FMax, Number::Unsigned) => Alu::UMax,
            (Alu::FMax, Number::Signed) => Alu::SMax,
            (alu, _) => alu,
        };
        let first = builder.integer(0);
        let mut whole = self.take(builder, place, Some(first));
        for sample in 1..samples {
            let sample = builder.integer(sample);
            let own = self.take(builder, place, Some(sample));
            for (whole, own) in whole.iter_mut().zip(own) {
                *whole = builder.alu(alu, &[*whole, own]);
            }
        }
        if alu == Alu::FAdd {
            let part = builder.float(1.0 / f64::from(samples), Width::W32);
            for whole in &mut whole {
                *whole = builder.fmul(*whole, part);
            }
        }
        whole
    }
}

/// Where the push constants of [`take_arguments`] are.
pub(crate) mod arguments {
    /// The arguments, the number of draws, and the draw's block: addresses.
    pub(crate) const FROM: u32 = 0;
    pub(crate) const COUNT: u32 = 2;
    pub(crate) const BLOCK: u32 = 4;
    /// Which draw it is, and whether it has indices.
    pub(crate) const NUMBER: u32 = 6;
    pub(crate) const HAS_INDICES: u32 = 7;
    pub(crate) const BYTES: usize = 8 * 4;
}

/// A compute shader that puts the arguments of a draw into its block, or none where the draw is
/// past how many there are.
pub(crate) fn take_arguments() -> Shader {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let address = |builder: &mut Builder, place: u32| {
        let halves = [place, place + 1].map(|place| push_constant(builder, place));
        builder.alu_to(Alu::Join, &halves, Width::W64)
    };
    let from = address(&mut builder, arguments::FROM);
    let count = address(&mut builder, arguments::COUNT);
    let block = address(&mut builder, arguments::BLOCK);
    let number = push_constant(&mut builder, arguments::NUMBER);
    let has_indices = push_constant(&mut builder, arguments::HAS_INDICES);
    let has_indices = builder.is_nonzero(has_indices);
    let load = |builder: &mut Builder, from: Value, further: u64, words: usize| {
        let by = builder.constant(further, Width::W64);
        let read = Kind::Read {
            space: Space::Global,
            address: builder.iadd(from, by),
            alignment: 4,
            access: Access::default(),
        };
        builder.several(read, Width::W32, words)
    };
    let count = load(&mut builder, count, 0, 1)[0];
    let is_there = builder.alu(Alu::ULess, &[number, count]);
    let zero = builder.integer(0);
    let first = load(&mut builder, from, 0, 4);
    let [with_indices, without] = [16, 12].map(|by| builder.constant(by, Width::W64));
    let by = builder.select(has_indices, with_indices, without);
    let last = builder.iadd(from, by);
    let last = load(&mut builder, last, 0, 1)[0];
    let base = builder.select(has_indices, first[3], zero);
    let words =
        [first[0], first[1], first[2], base, last].map(|word| builder.select(is_there, word, zero));
    let by = builder.constant(given::VERTICES.into(), Width::W64);
    let to = builder.iadd(block, by);
    let store = |builder: &mut Builder, further: u64, values: &[Value]| {
        let by = builder.constant(further, Width::W64);
        let address = builder.iadd(to, by);
        builder.effect(Kind::Write {
            space: Space::Global,
            address,
            values: Few::new(values),
            alignment: 4,
            access: Access::default(),
        });
    };
    store(&mut builder, 0, &words[..4]);
    store(&mut builder, 16, &words[4..]);
    let mut shader = builder.finish();
    shader.execution.workgroup = [1; 3];
    shader
}

/// Two halves of push constants as an address.
fn push_address(builder: &mut Builder, place: u32) -> Value {
    let halves = [place, place + 1].map(|place| push_constant(builder, place));
    builder.alu_to(Alu::Join, &halves, Width::W64)
}

/// A compute shader that copies the size of a launch from one address into its block at another,
/// and writes how many groups that takes to a third.
pub(crate) fn size_launch() -> Shader {
    use eggos_shader_compiler::rays::{LAUNCH_GROUP, launch};
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let [from, block, arguments] = [0, 2, 4].map(|place| push_address(&mut builder, place));
    let read = Kind::Read {
        space: Space::Global,
        address: from,
        alignment: 4,
        access: Access::default(),
    };
    let size = builder.several(read, Width::W32, 3);
    let groups: Vec<Value> = size
        .iter()
        .zip(LAUNCH_GROUP)
        .map(|(&own, group)| {
            let more = builder.iadd_constant(own, group - 1);
            let group = builder.integer(group);
            builder.alu(Alu::UDiv, &[more, group])
        })
        .collect();
    let by = builder.constant(launch::SIZE.into(), Width::W64);
    let to = builder.iadd(block, by);
    for (address, values) in [(to, &size), (arguments, &groups)] {
        builder.effect(Kind::Write {
            space: Space::Global,
            address,
            values: Few::new(values),
            alignment: 4,
            access: Access::default(),
        });
    }
    let mut shader = builder.finish();
    shader.execution.workgroup = [1; 3];
    shader
}

/// How texels lie in memory as a copy sees them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Packing {
    /// So many words, or a byte or two of one.
    Byte,
    Half,
    Words(u8),
    /// A depth of so many bits from zero to one, or a float.
    Unorm16,
    Unorm24,
    Float32,
}

/// Where the push constants of copies to and from memory are, by words. For a copy to an image
/// they follow those of the rectangle.
pub(crate) mod rows {
    /// The address, the bytes of a row and of an image, and the first texel in the image.
    pub(crate) const ADDRESS: u32 = 0;
    pub(crate) const ROW_BYTES: u32 = 2;
    pub(crate) const IMAGE_BYTES: u32 = 3;
    pub(crate) const ORIGIN: u32 = 5;
    /// For copies from an image: how many texels.
    pub(crate) const SIZE: u32 = 8;
    pub(crate) const WORDS: usize = 11;
}

/// Where the first word of [`rows`] is for a copy to an image.
pub(crate) const ROWS_AFTER_RECTANGLE: u32 = 10;

impl Packing {
    const fn bytes(self) -> u32 {
        match self {
            Packing::Byte => 1,
            Packing::Half | Packing::Unorm16 => 2,
            Packing::Unorm24 | Packing::Float32 => 4,
            Packing::Words(words) => words as u32 * 4,
        }
    }

    const fn width(self) -> Width {
        match self {
            Packing::Byte => Width::W8,
            Packing::Half | Packing::Unorm16 => Width::W16,
            _ => Width::W32,
        }
    }

    const fn count(self) -> usize {
        match self {
            Packing::Words(words) => words as usize,
            _ => 1,
        }
    }
}

/// The address of the texel at `place`, counted from the copy's first.
fn row_address(builder: &mut Builder, first: u32, place: [Value; 3], packing: Packing) -> Value {
    let start = push_address(builder, first + rows::ADDRESS);
    let row_bytes = push_constant(builder, first + rows::ROW_BYTES);
    let image_bytes = push_address(builder, first + rows::IMAGE_BYTES);
    let [x, y, z] = place.map(|axis| builder.alu_to(Alu::UToU, &[axis], Width::W64));
    let row_bytes = builder.alu_to(Alu::UToU, &[row_bytes], Width::W64);
    let texel_bytes = builder.constant(packing.bytes().into(), Width::W64);
    let mut address = start;
    for (along, bytes) in [(x, texel_bytes), (y, row_bytes), (z, image_bytes)] {
        let far = builder.alu(Alu::IMul, &[along, bytes]);
        address = builder.iadd(address, far);
    }
    address
}

/// A fragment shader that writes texels from memory: whole numbers, a depth or a stencil.
pub(crate) fn from_memory(packing: Packing, written: Written) -> Shader {
    let own = Fetching {
        written,
        taken: Taken::Fetched,
        dimensions: 2,
        is_arrayed: false,
        is_multisampled: false,
        sampler_at: 0,
    };
    let mut shader = own.shader();
    shader.inputs.clear();
    let mut builder = Builder::new(shader);
    let origin = |builder: &mut Builder, axis: u32| {
        push_constant(builder, ROWS_AFTER_RECTANGLE + rows::ORIGIN + axis)
    };
    let place = [0u8, 1].map(|axis| {
        let own = builder.system(SystemValue::FragmentCoordinate(axis));
        let own = builder.alu_to(Alu::FToU, &[own], Width::W32);
        let first = origin(&mut builder, axis.into());
        builder.alu(Alu::ISub, &[own, first])
    });
    let deep = origin(&mut builder, 2);
    let place = [place[0], place[1], deep];
    let address = row_address(&mut builder, ROWS_AFTER_RECTANGLE, place, packing);
    let read = Kind::Read {
        space: Space::Global,
        address,
        alignment: packing.bytes().min(4),
        access: Access::default(),
    };
    let mut values = builder.several(read, packing.width(), packing.count());
    if packing.width() != Width::W32 {
        values[0] = builder.alu_to(Alu::UToU, &[values[0]], Width::W32);
    }
    let most = match packing {
        Packing::Unorm16 => Some(0xFFFF),
        Packing::Unorm24 => Some(0xFF_FFFF),
        _ => None,
    };
    if let Some(most) = most {
        let bits = builder.integer(most);
        let whole = builder.alu(Alu::And, &[values[0], bits]);
        let whole = builder.alu_to(Alu::UToF, &[whole], Width::W32);
        let part = builder.float(1.0 / f64::from(most), Width::W32);
        values[0] = builder.fmul(whole, part);
    }
    match written {
        Written::Depth => write(&mut builder, slot::FRAGMENT_DEPTH, &values[..1]),
        Written::Stencil => write(&mut builder, slot::FRAGMENT_STENCIL, &values[..1]),
        _ => {
            let zero = builder.integer(0);
            values.resize(4, zero);
            write(&mut builder, 0, &values);
        }
    }
    builder.finish()
}

/// A compute shader that writes the texels of an image to memory, eight by eight in a group.
pub(crate) fn to_memory(packing: Packing, fetching: Fetching) -> Shader {
    const SIDE: u32 = 8;
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let own = [0u8, 1, 2].map(|axis| {
        let group = builder.system(SystemValue::WorkgroupId(axis));
        let side = if axis < 2 { SIDE } else { 1 };
        let first = builder.imul_constant(group, side);
        let own = builder.system(SystemValue::LocalInvocationId(axis));
        builder.iadd(first, own)
    });
    let mut is_inside = builder.truth(true);
    for (axis, &own) in (0..).zip(&own) {
        let size = push_constant(&mut builder, rows::SIZE + axis);
        let is_there = builder.alu(Alu::ULess, &[own, size]);
        is_inside = builder.alu(Alu::And, &[is_inside, is_there]);
    }
    builder.begin_if(is_inside);
    let place = [0u32, 1, 2].map(|axis| {
        let origin = push_constant(&mut builder, rows::ORIGIN + axis);
        builder.iadd(origin, own[axis as usize])
    });
    let mut texel = place[..usize::from(fetching.dimensions.min(2))].to_vec();
    if fetching.dimensions == 3 || fetching.is_arrayed {
        texel.push(place[2]);
    }
    let mut values = fetching.take(&mut builder, &texel, None);
    values.truncate(packing.count());
    let most = match packing {
        Packing::Unorm16 => Some(f64::from(0xFFFF)),
        Packing::Unorm24 => Some(f64::from(0xFF_FFFF)),
        _ => None,
    };
    if let Some(most) = most {
        let most = builder.float(most, Width::W32);
        let whole = builder.fmul(values[0], most);
        let whole = builder.alu(Alu::FRoundEven, &[whole]);
        values[0] = builder.alu_to(Alu::FToU, &[whole], Width::W32);
    }
    if packing.width() != Width::W32 {
        values[0] = builder.alu_to(Alu::UToU, &[values[0]], packing.width());
    }
    let address = row_address(&mut builder, 0, own, packing);
    builder.effect(Kind::Write {
        space: Space::Global,
        address,
        values: Few::new(&values),
        alignment: packing.bytes().min(4),
        access: Access::default(),
    });
    builder.end();
    let mut shader = builder.finish();
    shader.execution.workgroup = [SIDE, SIDE, 1];
    shader
}

#[cfg(test)]
mod tests {
    use super::*;
    use eggos_shader_compiler::check::check;

    #[test]
    fn our_own_shaders_are_well_formed() {
        check(&rectangle()).unwrap();
        check(&take_arguments()).unwrap();
        check(&size_launch()).unwrap();
        for (packing, written) in [
            (Packing::Byte, Written::Unsigned),
            (Packing::Half, Written::Unsigned),
            (Packing::Words(4), Written::Unsigned),
            (Packing::Unorm16, Written::Depth),
            (Packing::Unorm24, Written::Depth),
            (Packing::Float32, Written::Depth),
            (Packing::Byte, Written::Stencil),
        ] {
            check(&from_memory(packing, written)).unwrap();
            let own = Fetching {
                written,
                taken: Taken::Fetched,
                dimensions: 3,
                is_arrayed: false,
                is_multisampled: false,
                sampler_at: 0,
            };
            check(&to_memory(packing, own)).unwrap();
        }
        for written in [
            Written::Float,
            Written::Signed,
            Written::Unsigned,
            Written::Depth,
            Written::Stencil,
        ] {
            for taken in [
                Taken::Sampled,
                Taken::Fetched,
                Taken::Average(4),
                Taken::Least(2),
                Taken::Most(2),
                Taken::EachSample,
            ] {
                let is_multisampled = !matches!(taken, Taken::Sampled | Taken::Fetched);
                let own = Fetching {
                    written,
                    taken,
                    dimensions: 2,
                    is_arrayed: !is_multisampled,
                    is_multisampled,
                    sampler_at: 32,
                };
                check(&own.shader()).unwrap();
            }
        }
    }
}
