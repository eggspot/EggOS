//! The headers by which the texture unit knows images, buffers of texels and samplers.

use super::formats::{TexelFormat, texel_format};
use super::layout::{block_of, is_in_rows, sample_code, sample_grid};
use super::words::halves;
use crate::format::{Coding, Format, Numbers};
use crate::image::{
    Aspect, Beyond, BorderColour, BufferView, Compare, Filter, ImageView, Reduction, Sampler,
    ViewShape,
};

pub(super) const HEADER_WORDS: usize = 8;
type Header = [u32; HEADER_WORDS];

/// What kind of header it is, in its third word.
mod version {
    pub(super) const BUFFER: u32 = 0;
    pub(super) const ROWS: u32 = 2 << 21;
    pub(super) const BLOCKS: u32 = 3 << 21;
}

/// The shapes, in the fifth word.
mod shape {
    pub(super) const ONE: u32 = 0;
    pub(super) const TWO: u32 = 1;
    pub(super) const THREE: u32 = 2;
    pub(super) const CUBE: u32 = 3;
    pub(super) const ONE_LAYERED: u32 = 4;
    pub(super) const TWO_LAYERED: u32 = 5;
    pub(super) const BUFFER: u32 = 6;
    pub(super) const TWO_IN_ROWS: u32 = 7;
    pub(super) const CUBE_LAYERED: u32 = 8;
    pub(super) const SHIFT: u32 = 23;
}

const BORDER_FROM_SAMPLER: u32 = 7 << 29;
const IS_SRGB: u32 = 1 << 22;
const FROM_ZERO_TO_ONE: u32 = 1 << 31;
const FINE_LEVELS: u32 = 0b111 << 16;
const SPREADS: u32 = 2 << 23 | 1 << 25;

/// An image that reads zeros everywhere.
pub(super) const NO_IMAGE: Header = [
    0x1D | 2 << 7 | 2 << 10 | 2 << 13 | 2 << 16,
    0,
    version::BLOCKS,
    0,
    shape::TWO_LAYERED << shape::SHIFT | BORDER_FROM_SAMPLER,
    FROM_ZERO_TO_ONE,
    SPREADS,
    1,
];

/// What shaders see of a view: its format, and the part of it that they ask for.
fn seen_format(view: &ImageView) -> Option<TexelFormat> {
    let is_stencil = view.aspect == Aspect::Stencil;
    let image = view.image.description.format;
    let format = match image.is_depth_or_stencil() {
        true => image,
        false => view.format,
    };
    texel_format(format, is_stencil)
}

/// Where a slice or a layer of a level starts, from the start of the image.
pub(super) fn part_offset(view: &ImageView, level: u32, layer: u32) -> u64 {
    let layout = &view.image.layout;
    let place = &layout.levels[level as usize];
    let step = match view.image.description.dimension {
        crate::image::Dimension::Three => place.slice_bytes,
        _ => layout.layer_bytes,
    };
    place.offset + step * u64::from(layer)
}

/// The header of a view of an image that is seen at `address`.
pub(super) fn image_words(view: &ImageView, address: u64, is_written: bool) -> Option<Header> {
    let description = &view.image.description;
    let layout = &view.image.layout;
    let format = seen_format(view)?;
    let is_recoded =
        description.format.is_compressed() != view.format.is_compressed() && !is_depth(view);
    let is_deep = description.dimension == crate::image::Dimension::Three;
    let as_layers = is_deep && view.shape != ViewShape::Three;
    let is_alone = is_recoded || as_layers;
    let first_level = view.first_level;
    let block = match is_alone {
        true => block_of(description, layout, first_level),
        false => block_of(description, layout, 0),
    };
    let start = match (is_alone, is_deep && !as_layers) {
        (true, true) => layout.levels[first_level as usize].offset,
        (true, false) => part_offset(view, first_level, view.first_layer),
        (false, true) => 0,
        (false, false) => layout.layer_bytes * u64::from(view.first_layer),
    };
    let mut size = match is_alone {
        true => view.size(),
        false => description.level_size(0),
    };
    if is_written && description.samples > 1 {
        let [across, down] = sample_grid(description.samples);
        size = [size[0] * across, size[1] * down, size[2]];
    }
    let layers = view.layers.max(1);
    let deep = match view.shape {
        ViewShape::Three => size[2],
        ViewShape::Cube => (layers / 6).max(1),
        ViewShape::One | ViewShape::Two => layers,
    };
    let [low, high] = halves(address + start);
    let mut words = [0; HEADER_WORDS];
    words[0] = format.word(view.sources);
    words[1] = low;
    words[2] = high;
    let rows = is_in_rows(layout);
    let own_shape = match (view.shape, view.is_arrayed) {
        (ViewShape::One | ViewShape::Two, _) if rows => shape::TWO_IN_ROWS,
        (ViewShape::One, false) => shape::ONE,
        (ViewShape::One, true) => shape::ONE_LAYERED,
        (ViewShape::Two, false) => shape::TWO,
        (ViewShape::Two, true) => shape::TWO_LAYERED,
        (ViewShape::Three, _) => shape::THREE,
        (ViewShape::Cube, false) => shape::CUBE,
        (ViewShape::Cube, true) => shape::CUBE_LAYERED,
    };
    if rows {
        words[2] |= version::ROWS;
        words[3] = layout.levels[0].row_bytes >> 5;
    } else {
        words[2] |= version::BLOCKS;
        words[3] = block.down << 3 | block.deep << 6 | block.across << 10;
    }
    let (least, most, all) = match is_alone {
        true => (0, 0, 0),
        false => (
            first_level,
            first_level + view.levels.max(1) - 1,
            description.levels.max(1) - 1,
        ),
    };
    words[3] |= FINE_LEVELS | all << 28;
    let is_srgb = view.format.layout().numbers == Numbers::Srgb;
    let [across, down, deep] = [size[0], size[1], deep].map(|side| side - 1);
    words[4] = across & 0x1_FFFF
        | (deep >> 14 & 1) << 17
        | (down >> 16 & 1) << 18
        | if is_srgb { IS_SRGB } else { 0 }
        | own_shape << shape::SHIFT
        | BORDER_FROM_SAMPLER;
    words[5] = down & 0xFFFF | (deep & 0x3FFF) << 16 | FROM_ZERO_TO_ONE;
    words[6] = SPREADS;
    let clamp = parts_of_256(view.least_level.get() - first_level as f32, 0xFFF);
    words[7] = least | most << 4 | sample_code(description.samples) << 8 | clamp << 12;
    Some(words)
}

fn is_depth(view: &ImageView) -> bool {
    view.image.description.format.is_depth_or_stencil()
}

/// A number no less than zero in parts of 256.
fn parts_of_256(value: f32, most: u32) -> u32 {
    ((value.max(0.0) * 256.0) as u32).min(most)
}

/// The header of a buffer of texels.
pub(super) fn texel_words(view: &BufferView) -> Option<Header> {
    let is_plain = matches!(
        view.format.layout().coding,
        Coding::Plain { .. } | Coding::SharedExponent
    );
    let format = texel_format(view.format, false).filter(|_| is_plain && view.texels > 0)?;
    let [low, high] = halves(view.address);
    let last = view.texels - 1;
    let is_srgb = view.format.layout().numbers == Numbers::Srgb;
    Some([
        format.word(crate::image::AS_IT_IS),
        low,
        high | version::BUFFER,
        last >> 16,
        last & 0xFFFF | if is_srgb { IS_SRGB } else { 0 } | shape::BUFFER << shape::SHIFT,
        0,
        0,
        0,
    ])
}

const fn beyond_code(beyond: Beyond) -> u32 {
    match beyond {
        Beyond::Repeat => 0,
        Beyond::RepeatMirrored => 1,
        Beyond::Side => 2,
        Beyond::Border => 3,
        Beyond::SideAndBorder => 4,
        Beyond::MirroredOnce => 5,
    }
}

pub(super) const fn compare_code(compare: Compare) -> u32 {
    match compare {
        Compare::Never => 0,
        Compare::Less => 1,
        Compare::Equal => 2,
        Compare::LessOrEqual => 3,
        Compare::Greater => 4,
        Compare::NotEqual => 5,
        Compare::GreaterOrEqual => 6,
        Compare::Always => 7,
    }
}

const fn border_words(border: BorderColour) -> [u32; 4] {
    const ONE: u32 = 0x3F80_0000;
    match border {
        BorderColour::Transparent => [0; 4],
        BorderColour::Black => [0, 0, 0, ONE],
        BorderColour::White => [ONE; 4],
        BorderColour::Own(words) => words,
    }
}

/// A part of a border's colour as images along the curve of sRGB have it, in eight bits.
fn curved(word: u32) -> u32 {
    let even = f32::from_bits(word).clamp(0.0, 1.0);
    (crate::texel::to_srgb(even) * 255.0 + 0.5) as u32
}

/// The header of a sampler.
pub(super) fn sampler_words(sampler: &Sampler) -> Header {
    const COMPARES: u32 = 1 << 9;
    const STRAIGHTENS: u32 = 1 << 13;
    const TWO_BY_TWO: u32 = 1 << 14 | 1 << 17;
    const SMALLER_BY_AREA: u32 = 3;
    const NO_LEVELS: u32 = 1;
    const BETWEEN_SIDES: u32 = 2 << 8;
    const COUNTS_TEXELS: u32 = 1 << 25;
    let [across, down, deep] = sampler.beyond.map(beyond_code);
    let anisotropy = match sampler.anisotropy {
        16.. => 7,
        12.. => 6,
        sides => sides >> 1,
    };
    let compare = sampler
        .compare
        .map_or(0, |compare| COMPARES | compare_code(compare) << 10);
    let first = across | down << 3 | deep << 6 | compare | STRAIGHTENS | TWO_BY_TWO;
    let filter = |filter: Filter| match filter {
        Filter::Nearest => 1,
        Filter::Linear => 2,
    };
    let smaller = match sampler.smaller {
        Filter::Linear if anisotropy > 0 => SMALLER_BY_AREA,
        own => filter(own),
    };
    let levels = match (sampler.has_no_levels, sampler.between_levels) {
        (true, _) => NO_LEVELS,
        (_, Filter::Nearest) => 2,
        (_, Filter::Linear) => 3,
    };
    let reduction = match sampler.reduction {
        Reduction::Average => 0,
        Reduction::Least => 1,
        Reduction::Most => 2,
    };
    let bias = (sampler.level_bias.get() * 256.0).clamp(-4096.0, 4095.0) as i32 as u32;
    let trilinear = match sampler.anisotropy {
        12.. => 0,
        4.. => 6,
        2.. => 4,
        _ => 0,
    };
    let second = filter(sampler.larger)
        | smaller << 4
        | levels << 6
        | if sampler.is_seamless {
            BETWEEN_SIDES
        } else {
            0
        }
        | reduction << 10
        | (bias & 0x1FFF) << 12
        | if sampler.counts_texels {
            COUNTS_TEXELS
        } else {
            0
        }
        | trilinear << 26;
    let border = border_words(sampler.border);
    let [red, green, blue] = [0, 1, 2].map(|place: usize| curved(border[place]));
    let ends = [sampler.least_level, sampler.most_level].map(|end| parts_of_256(end.get(), 0xFFF));
    [
        first | anisotropy << 20,
        second,
        ends[0] | ends[1] << 12 | red << 24,
        green << 12 | blue << 20,
        border[0],
        border[1],
        border[2],
        border[3],
    ]
}

/// Whether a format's texels can be read from a buffer.
pub(super) fn is_in_buffers(format: Format) -> bool {
    matches!(
        format.layout().coding,
        Coding::Plain { .. } | Coding::SharedExponent
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{Dimension, Float, Image, ImageDescription, ImageUse, Tiling};
    use crate::nvidia::layout::layout_of;

    fn view(size: [u32; 3], levels: u32, layers: u32, format: Format) -> ImageView {
        let description = ImageDescription {
            dimension: Dimension::Two,
            format,
            size,
            levels,
            layers,
            samples: 1,
            uses: ImageUse::SAMPLED,
            tiling: Tiling::Best,
        };
        ImageView::whole(Image {
            address: 0x12_3456_0000,
            description,
            layout: layout_of(&description).unwrap(),
        })
    }

    #[test]
    fn a_header_describes_all_levels_of_its_layers() {
        let mut own = view([640, 480, 1], 10, 6, Format::Rgba8Unorm);
        (own.first_layer, own.layers) = (2, 3);
        (own.first_level, own.levels) = (1, 4);
        own.least_level = Float::of(2.5);
        let words = image_words(&own, 0x12_3456_0000, false).unwrap();
        let start = 0x12_3456_0000 + 2 * own.image.layout.layer_bytes;
        assert_eq!([words[1], words[2] & 0xFFFF], halves(start));
        assert_eq!(words[2] >> 21, 3);
        assert_eq!(words[3] >> 28, 9);
        assert_eq!(words[3] >> 3 & 7, 4);
        assert_eq!((words[4] & 0x1_FFFF, words[4] >> 23 & 0xF), (639, 5));
        assert_eq!((words[5] & 0xFFFF, words[5] >> 16 & 0x3FFF), (479, 2));
        assert_eq!(words[7], 1 | 4 << 4 | 384 << 12);
    }

    #[test]
    fn blocks_seen_as_texels_are_a_level_alone() {
        let mut own = view([256, 256, 1], 9, 1, Format::Bc7Unorm);
        own.format = Format::Rgba32Uint;
        (own.first_level, own.levels) = (2, 1);
        let words = image_words(&own, 0x1_0000_0000, true).unwrap();
        assert_eq!(words[1], own.image.layout.levels[2].offset as u32);
        assert_eq!((words[4] & 0x1_FFFF, words[5] & 0xFFFF), (15, 15));
        assert_eq!((words[3] >> 28, words[7]), (0, 0));
    }

    #[test]
    fn samplers_keep_their_limits() {
        let own = Sampler {
            smaller: Filter::Linear,
            anisotropy: 8,
            compare: Some(Compare::LessOrEqual),
            level_bias: Float::of(-1.0),
            least_level: Float::of(1.5),
            border: BorderColour::White,
            ..Sampler::default()
        };
        let words = sampler_words(&own);
        assert_eq!(words[0] & 0x1FFF, 2 | 2 << 3 | 2 << 6 | 1 << 9 | 3 << 10);
        assert_eq!(words[0] >> 20 & 7, 4);
        assert_eq!(words[1] >> 4 & 3, 3);
        assert_eq!(words[1] >> 12 & 0x1FFF, 0x1F00);
        assert_eq!(words[2], 384 | 0xFFF << 12 | 255 << 24);
        assert_eq!(words[3], 255 << 12 | 255 << 20);
    }

    #[test]
    fn a_buffer_of_texels_can_be_long() {
        let own = BufferView {
            address: 0x5_0000_0010,
            format: Format::R32Float,
            texels: 0x12_3456,
        };
        let words = texel_words(&own).unwrap();
        assert_eq!((words[1], words[2]), (0x10, 5));
        assert_eq!((words[3], words[4] & 0xFFFF), (0x12, 0x3455));
        assert_eq!(texel_words(&BufferView { texels: 0, ..own }), None);
    }
}
