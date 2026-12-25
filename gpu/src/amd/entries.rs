//! The descriptors that shaders load from tables: eight words for an image, four for a buffer or
//! a sampler. The words changed a little with every generation.

use super::formats::{ReadFormat, buffer_bits, channel_places, read_format, select, word_format};
use super::layout::{is_in_rows, own};
use crate::format::Coding;
use crate::image::{
    Aspect, Beyond, BorderColour, BufferView, Compare, Dimension, Filter, ImageView, Reduction,
    Sampler, Source, ViewShape,
};
use eggos_shader_compiler::amd::Generation;

pub(super) const IMAGE_WORDS: usize = 8;
pub(super) const SAMPLER_WORDS: usize = 4;

const STRUCTURED: u32 = 0;
const RAW: u32 = 3;

/// The last word of a buffer's descriptor, for one whose place counts in elements or in bytes.
pub(super) fn buffer_end(
    code: u32,
    places: [u32; 4],
    is_structured: bool,
    generation: Generation,
) -> u32 {
    let bits = buffer_bits(code, places, generation);
    let check = if is_structured { STRUCTURED } else { RAW };
    match generation {
        Generation::Gfx9 => bits,
        Generation::Gfx10 | Generation::Gfx10_3 => bits | 1 << 24 | check << 28,
        _ => bits | check << 28,
    }
}

/// A buffer of bytes.
pub(super) fn buffer_words(address: u64, bytes: u32, generation: Generation) -> [u32; 4] {
    let places = [4, 5, 6, 7];
    let end = buffer_end(word_format(generation), places, false, generation);
    [address as u32, (address >> 32) as u32, bytes, end]
}

/// Texels in memory in one row.
pub(super) fn texel_words(view: &BufferView, generation: Generation) -> Option<[u32; 4]> {
    let format = read_format(view.format, false, generation)?;
    let places = channel_places(view.format);
    let stride = view.format.bytes();
    Some([
        view.address as u32,
        (view.address >> 32) as u32 | stride << 16,
        view.texels,
        buffer_end(format.code, places, true, generation),
    ])
}

/// The hardware's names for shapes.
mod shape {
    pub(super) const ONE: u32 = 8;
    pub(super) const TWO: u32 = 9;
    pub(super) const THREE: u32 = 10;
    pub(super) const CUBE: u32 = 11;
    pub(super) const ONE_ARRAY: u32 = 12;
    pub(super) const TWO_ARRAY: u32 = 13;
    pub(super) const TWO_SAMPLES: u32 = 14;
    pub(super) const TWO_SAMPLES_ARRAY: u32 = 15;
}

fn shape_of(view: &ImageView, generation: Generation) -> u32 {
    let has_samples = view.image.description.samples > 1;
    let is_flat = generation == Generation::Gfx9;
    match (view.shape, view.is_arrayed) {
        (ViewShape::One, false) if !is_flat => shape::ONE,
        (ViewShape::One, true) if !is_flat => shape::ONE_ARRAY,
        (ViewShape::One | ViewShape::Two, false) if has_samples => shape::TWO_SAMPLES,
        (ViewShape::One | ViewShape::Two, true) if has_samples => shape::TWO_SAMPLES_ARRAY,
        (ViewShape::One | ViewShape::Two, false) => shape::TWO,
        (ViewShape::One | ViewShape::Two, true) => shape::TWO_ARRAY,
        (ViewShape::Three, _) => shape::THREE,
        (ViewShape::Cube, _) => shape::CUBE,
    }
}

/// How the colour beyond an image's sides is turned round with the channels.
fn border_order(places: [u32; 4]) -> u32 {
    match places {
        [6, 5, 4, _] => 4,
        [5, 4, ..] => 5,
        [5, 6, 7, 4] => 3,
        [7, 6, 5, 4] => 2,
        _ => 0,
    }
}

fn source_place(source: Source, places: [u32; 4]) -> u32 {
    match source {
        Source::Red => places[0],
        Source::Green => places[1],
        Source::Blue => places[2],
        Source::Alpha => places[3],
        Source::Zero => select::ZERO,
        Source::One => select::ONE,
    }
}

fn fixed(value: f32, bits: u32, whole: f32) -> u32 {
    (value.clamp(0.0, whole) * (1u32 << bits) as f32) as u32
}

/// An image's descriptor, or `None` for a format that the GPU can't read.
pub(super) fn image_words(
    view: &ImageView,
    is_written: bool,
    generation: Generation,
) -> Option<[u32; IMAGE_WORDS]> {
    let description = &view.image.description;
    let layout = &view.image.layout;
    let is_stencil = view.aspect == Aspect::Stencil;
    let ReadFormat { code } = read_format(view.format, is_stencil, generation)?;
    let places = channel_places(view.format);
    let selects = view
        .sources
        .iter()
        .enumerate()
        .fold(0, |all, (channel, source)| {
            all | source_place(*source, places) << (3 * channel)
        });
    let (order, starts_at, vega_pitch) = match is_stencil {
        true => (
            layout.own[own::STENCIL_ORDER],
            layout.own[own::STENCIL_AT],
            layout.own[own::STENCIL_PITCH],
        ),
        false => (layout.own[own::ORDER], 0, layout.own[own::PITCH]),
    };
    let order = order as u32;
    let has_rows = is_in_rows(layout);
    let sees_blocks = description.format.is_compressed() && !view.format.is_compressed();
    let [mut across, mut down, deep] = match sees_blocks {
        true => description.level_blocks(0),
        false => description.level_size(0),
    };
    let mut address = view.image.address + starts_at;
    let samples = description.samples.max(1);
    let (mut first_level, mut last_level) =
        (view.first_level, view.first_level + view.levels.max(1) - 1);
    let mut most_level = description.levels - 1;
    if samples > 1 {
        (first_level, last_level) = (0, samples.ilog2());
        most_level = samples.ilog2();
    }
    if has_rows && view.first_level == 0 {
        address += layout.levels[0].offset;
    }
    let texel_bytes = match description.format.layout().coding {
        Coding::DepthStencil { .. } => 4,
        _ => description.format.bytes(),
    };
    let row_texels = layout.levels[0].row_bytes / texel_bytes.max(1);
    let is_three = view.shape == ViewShape::Three;
    let (first_layer, last_layer) = match is_three {
        true if is_written => (
            view.first_layer,
            view.first_layer + view.layers.max(1).min(deep) - 1,
        ),
        true => (0, deep - 1),
        false => (view.first_layer, view.first_layer + view.layers.max(1) - 1),
    };
    let is_slices = description.dimension == Dimension::Three && is_written;
    let kind = shape_of(view, generation);
    let least = view.least_level.get();
    let mut words = [0u32; IMAGE_WORDS];
    words[0] = (address >> 8) as u32;
    words[1] = (address >> 40) as u32 & 0xFF;
    across -= 1;
    down -= 1;
    words[3] = selects | order << 20 | kind << 28;
    const SPEED: u32 = 4;
    match generation {
        Generation::Gfx9 => {
            let pitch = match has_rows {
                true => row_texels - 1,
                false => vega_pitch as u32,
            };
            words[1] |= fixed(least, 8, 15.0) << 8 | (code & 0x3F) << 20 | (code >> 6) << 26;
            words[2] = across | down << 14 | SPEED << 28;
            words[3] |= first_level << 12 | last_level << 16;
            words[4] = last_layer | pitch << 13 | border_order(places) << 29;
            words[5] = first_layer | most_level << 28;
        }
        Generation::Gfx12 => {
            const FLOOR_BITS: u32 = 8;
            let least = fixed(least, FLOOR_BITS, 15.0);
            words[1] |= most_level << 12 | code << 17 | first_level << 25 | (across & 3) << 30;
            words[2] = across >> 2 | down << 14;
            let is_block_view = sees_blocks && description.levels > 1;
            words[3] |=
                u32::from(is_block_view) << 12 | last_level << 15 | border_order(places) << 25;
            words[4] = last_layer | first_layer << 16;
            words[5] = u32::from(is_slices) << 4 | SPEED << 20 | (least & 0x3F) << 26;
            const LARGEST_COMPRESSED: u32 = 1 << 15 | 2 << 17;
            words[6] = least >> 6 | LARGEST_COMPRESSED;
        }
        _ => {
            let is_late = generation >= Generation::Gfx11;
            let least = fixed(least, 8, 15.0);
            words[1] |= code << 20 | (across & 3) << 30;
            words[2] = across >> 2 | down << 14;
            words[3] |= first_level << 12 | last_level << 16 | border_order(places) << 25;
            words[4] = last_layer | first_layer << 16;
            words[5] = u32::from(is_slices) | SPEED << 20;
            if is_late {
                words[1] |= most_level << 16;
                words[5] |= (least & 0x1F) << 27;
                words[6] = least >> 5;
            } else {
                words[1] |= least << 8;
                words[2] |= 1 << 31;
                words[5] |= most_level << 4;
            }
        }
    }
    let has_own_pitch = has_rows && generation >= Generation::Gfx10_3 && !is_three;
    if has_own_pitch && !view.is_arrayed {
        let pitch = row_texels - 1;
        let (mask, high) = match generation {
            Generation::Gfx12 => (0x3FFF, 14),
            _ => (0x1FFF, 13),
        };
        words[4] = first_layer << 16 | pitch & mask | (pitch >> high) << high;
    }
    Some(words)
}

fn clamp_of(beyond: Beyond) -> u32 {
    match beyond {
        Beyond::Repeat => 0,
        Beyond::RepeatMirrored => 1,
        Beyond::Side => 2,
        Beyond::MirroredOnce => 3,
        Beyond::SideAndBorder => 4,
        Beyond::Border => 6,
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

/// A sampler's descriptor; `border` is where its own colour is in the list of those.
pub(super) fn sampler_words(
    sampler: &Sampler,
    border: u32,
    generation: Generation,
) -> [u32; SAMPLER_WORDS] {
    let anisotropy = match sampler.anisotropy {
        0 | 1 => 0,
        count => count.min(16).ilog2(),
    };
    let has_average = sampler.reduction == Reduction::Average;
    let compares = sampler.compare.is_some();
    let is_nearest = sampler.larger == Filter::Nearest && sampler.smaller == Filter::Nearest;
    let filter_mode = match sampler.reduction {
        Reduction::Average => 0,
        Reduction::Least => 1,
        Reduction::Most => 2,
    };
    let filter = |own: Filter| match (own, anisotropy > 0) {
        (Filter::Nearest, false) => 0,
        (Filter::Linear, false) => 1,
        (Filter::Nearest, true) => 2,
        (Filter::Linear, true) => 3,
    };
    let [across, down, deep] = sampler.beyond.map(clamp_of);
    let is_old = generation == Generation::Gfx9;
    let truncates = is_nearest && !compares && has_average;
    let first = across
        | down << 3
        | deep << 6
        | anisotropy << 9
        | compare_code(sampler.compare.unwrap_or(Compare::Never)) << 12
        | u32::from(sampler.counts_texels) << 15
        | (anisotropy >> 1) << 16
        | anisotropy << 21
        | u32::from(truncates) << 27
        | u32::from(!sampler.is_seamless) << 28
        | filter_mode << 29
        | u32::from(is_old) << 31;
    let most = match sampler.has_no_levels {
        true => sampler.least_level.get(),
        false => sampler.most_level.get(),
    };
    let speed = if anisotropy > 0 { anisotropy + 6 } else { 0 };
    let between = match (sampler.has_no_levels, sampler.between_levels) {
        (true, _) => 0,
        (false, Filter::Nearest) => 1,
        (false, Filter::Linear) => 2,
    };
    let (kind, border) = match sampler.border {
        BorderColour::Transparent => (0, 0),
        BorderColour::Black => (1, 0),
        BorderColour::White => (2, 0),
        BorderColour::Own(_) => (3, border),
    };
    let limit = if is_old { 16.0 } else { 31.0 };
    let bias = (sampler.level_bias.get().clamp(-limit, limit) * 256.0) as i32 as u32 & 0x3FFF;
    let filters = filter(sampler.larger) << 20 | filter(sampler.smaller) << 22 | between << 26;
    let least = sampler.least_level.get();
    let mut words = [first, 0, bias | filters, kind << 30];
    if generation == Generation::Gfx12 {
        words[1] = fixed(least, 8, 17.0) | fixed(most, 8, 17.0) << 13;
        words[2] |= (speed & 3) << 30 | 1 << 29;
        words[3] |= speed >> 2;
    } else {
        words[1] = fixed(least, 8, 15.0) | fixed(most, 8, 15.0) << 12 | speed << 24;
        words[2] |= if is_old { 1 << 30 | 1 << 31 } else { 1 << 29 };
    }
    words[3] |= match generation >= Generation::Gfx11 {
        true => border << 18,
        false => border,
    };
    words
}

#[cfg(test)]
mod tests {
    use super::super::layout::layout_of;
    use super::*;
    use crate::format::Format;
    use crate::image::{Float, Image, ImageDescription, ImageUse, Tiling};

    fn view(format: Format, size: [u32; 3], levels: u32, generation: Generation) -> ImageView {
        let description = ImageDescription {
            dimension: Dimension::Two,
            format,
            size,
            levels,
            layers: 1,
            samples: 1,
            uses: ImageUse::SAMPLED,
            tiling: Tiling::Best,
        };
        ImageView::whole(Image {
            address: 0x12_3456_0000,
            description,
            layout: layout_of(&description, generation).unwrap(),
        })
    }

    #[test]
    fn an_image_s_words_say_its_size_and_place() {
        let own = view(Format::Bgra8Unorm, [1920, 1080, 1], 11, Generation::Gfx10_3);
        let words = image_words(&own, false, Generation::Gfx10_3).unwrap();
        assert_eq!(words[0], 0x1234_5600);
        assert_eq!(words[1] >> 20 & 0x1FF, 56);
        let across = words[1] >> 30 | (words[2] & 0xFFF) << 2;
        assert_eq!((across, words[2] >> 14 & 0x3FFF), (1919, 1079));
        assert_eq!(words[3] & 0xFFF, 6 | 5 << 3 | 4 << 6 | 7 << 9);
        assert_eq!(words[3] >> 16 & 0xF, 10);
        assert_eq!(words[3] >> 28, shape::TWO);
        assert_eq!(words[5] >> 4 & 0xF, 10);
    }

    #[test]
    fn rdna_4_has_its_levels_elsewhere() {
        let own = view(Format::Rgba16Float, [64, 32, 1], 7, Generation::Gfx12).part(3, 0);
        let words = image_words(&own, false, Generation::Gfx12).unwrap();
        assert_eq!(words[1] >> 17 & 0xFF, 57);
        assert_eq!((words[1] >> 12 & 0x1F, words[1] >> 25 & 0x1F), (6, 3));
        assert_eq!(words[3] >> 15 & 0x1F, 3);
        assert_eq!(words[3] >> 20 & 0x1F, 3);
    }

    #[test]
    fn a_stencil_is_read_from_its_own_place() {
        let generation = Generation::Gfx11;
        let mut own = view(Format::D32FloatS8Uint, [256, 256, 1], 1, generation);
        own.aspect = Aspect::Stencil;
        let words = image_words(&own, false, generation).unwrap();
        assert_eq!(words[0], 0x1234_5600 + (4 << 8));
        assert_eq!(words[1] >> 20 & 0xFF, 5);
    }

    #[test]
    fn samplers_say_how_levels_and_sides_are_taken() {
        let sampler = Sampler {
            larger: Filter::Linear,
            smaller: Filter::Linear,
            between_levels: Filter::Linear,
            anisotropy: 16,
            level_bias: Float::of(-1.0),
            border: BorderColour::Own([1; 4]),
            ..Sampler::default()
        };
        let words = sampler_words(&sampler, 5, Generation::Gfx11);
        assert_eq!(words[0] & 0x1FF, 2 | 2 << 3 | 2 << 6);
        assert_eq!(words[0] >> 9 & 7, 4);
        assert_eq!(words[2] & 0x3FFF, 0x3F00);
        assert_eq!((words[2] >> 20 & 3, words[2] >> 26 & 3), (3, 2));
        assert_eq!(words[3], 3 << 30 | 5 << 18);
        let old = sampler_words(&sampler, 5, Generation::Gfx9);
        assert_eq!(old[3], 3 << 30 | 5);
        assert_eq!(old[0] >> 31, 1);
    }

    #[test]
    fn buffers_of_bytes_check_their_end_in_bytes() {
        let words = buffer_words(0x12_0000_1000, 256, Generation::Gfx10);
        assert_eq!(words[..3], [0x1000, 0x12, 256]);
        assert_eq!(words[3] >> 28, 3);
        assert_eq!(words[3] >> 12 & 0x7F, 22);
    }
}
