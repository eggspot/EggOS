//! The states that the GPU reads surfaces, samplers and the colours beyond an image's sides
//! from. A table of a program's only names where such a state is.

use super::formats::{Order, surface_format, written_code};
use super::layout::{Tile, level_place, plane_of};
use crate::format::Coding;
use crate::image::{
    Aspect, Beyond, BorderColour, BufferView, Compare, Dimension, Filter, ImageUse, ImageView,
    Reduction, Sampler, Source, ViewShape,
};
use crate::words::halves;
use eggos_shader_compiler::intel::Generation;

pub(super) const SURFACE_WORDS: usize = 16;
pub(super) const SAMPLER_WORDS: usize = 4;

/// Memory as the GPU keeps it, by the index into the kernel's table of kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MemoryKinds {
    pub cached: u32,
    pub shown: u32,
}

impl MemoryKinds {
    /// The kind as commands and states have it.
    pub(super) const fn usual(self) -> u32 {
        self.cached << 1
    }

    fn of(self, view: &ImageView) -> u32 {
        match view.image.description.uses.has(ImageUse::SHOWN) {
            true => self.shown << 1,
            false => self.usual(),
        }
    }
}

mod shape {
    pub(super) const ONE: u32 = 0;
    pub(super) const TWO: u32 = 1;
    pub(super) const THREE: u32 = 2;
    pub(super) const CUBE: u32 = 3;
    pub(super) const BUFFER: u32 = 4;
    pub(super) const SCRATCH: u32 = 6;
    pub(super) const NOTHING: u32 = 7;
}

const BYTES: u32 = 511;
const WORDS: u32 = 215;

/// Has what shaders write stay in their own cache for as long as it can.
fn near_cache(generation: Generation) -> u32 {
    const WRITES_BACK: u32 = 2 << 16;
    match generation >= Generation::Gfx12Half {
        true => WRITES_BACK,
        false => 0,
    }
}

/// For whom an image's state is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reader {
    Sampler,
    /// Shaders that also write.
    Writer,
    Target,
}

const fn source_code(source: Source) -> u32 {
    match source {
        Source::Zero => 0,
        Source::One => 1,
        Source::Red => 4,
        Source::Green => 5,
        Source::Blue => 6,
        Source::Alpha => 7,
    }
}

/// Where each channel comes from, in the bits of the state.
fn channels(view: &ImageView, order: Order, reader: Reader) -> u32 {
    let sources = match reader {
        Reader::Target => crate::image::AS_IT_IS,
        _ => view.sources,
    };
    let is_depth = matches!(
        view.image.description.format.layout().coding,
        Coding::DepthStencil { .. }
    );
    let code = |source: Source| match (is_depth, source) {
        (true, Source::Green | Source::Blue) => source_code(Source::Zero),
        (true, Source::Alpha) => source_code(Source::One),
        _ => source_code(order.place(source)),
    };
    let [red, green, blue, alpha] = sources.map(code);
    alpha << 16 | blue << 19 | green << 22 | red << 25
}

/// The size of the first level as the state has it, and where a part that is seen alone starts:
/// its address and its place in the tile.
struct Seen {
    size: [u32; 2],
    address: u64,
    place: u32,
    is_alone: bool,
}

/// How a view sees the blocks of a compressed image as texels. The GPU would round the sizes
/// of later levels in another way, so one of them is seen as an image of its own.
fn seen_blocks(view: &ImageView, generation: Generation) -> Seen {
    const TILE_BYTES: u32 = 128;
    const TILE_ROWS: u32 = 32;
    let description = &view.image.description;
    let [across, down, _] = description.level_blocks(view.first_level);
    let address = view.image.address;
    if view.first_level == 0 {
        return Seen {
            size: [across, down],
            address,
            place: 0,
            is_alone: false,
        };
    }
    let plane = plane_of(&view.image.layout, false);
    let bytes = description.format.bytes();
    let [x, y] = level_place(description, generation, view.first_level);
    let row = y + plane.layer_rows * view.first_layer;
    let x = x * bytes;
    let tiles = u64::from(row / TILE_ROWS) * u64::from(plane.row_bytes * TILE_ROWS)
        + u64::from(x / TILE_BYTES) * u64::from(TILE_BYTES * TILE_ROWS);
    let left = x % TILE_BYTES / bytes;
    let above = row % TILE_ROWS;
    Seen {
        size: [across, down],
        address: address + tiles,
        place: (above / 4) << 21 | (left / 4) << 25,
        is_alone: true,
    }
}

fn seen(view: &ImageView, generation: Generation) -> Seen {
    let description = &view.image.description;
    let sees_blocks = description.format.is_compressed() && !view.format.is_compressed();
    if sees_blocks && view.layers <= 1 && description.dimension != Dimension::Three {
        return seen_blocks(view, generation);
    }
    let [across, down, _] = match sees_blocks {
        true => {
            let [across, down, deep] = description.level_blocks(view.first_level);
            [across << view.first_level, down << view.first_level, deep]
        }
        false => description.level_size(0),
    };
    Seen {
        size: [across, down],
        address: view.image.address,
        place: 0,
        is_alone: false,
    }
}

/// An image's state, or `None` for a format that the GPU can't use so.
pub(super) fn image_words(
    view: &ImageView,
    reader: Reader,
    generation: Generation,
    kinds: MemoryKinds,
) -> Option<[u32; SURFACE_WORDS]> {
    const NO_SHARED_TILE: u32 = 15 << 8;
    let description = &view.image.description;
    let is_stencil = view.aspect == Aspect::Stencil;
    let format = surface_format(view.format, is_stencil, generation)?;
    let is_usable = match reader {
        Reader::Sampler => true,
        Reader::Writer => format.is_written,
        Reader::Target => format.is_target,
    };
    if !is_usable {
        return None;
    }
    let code = match reader {
        Reader::Writer => written_code(view.format, format.code, generation),
        _ => format.code,
    };
    let plane = plane_of(&view.image.layout, is_stencil);
    let seen = seen(view, generation);
    let is_deep = description.dimension == Dimension::Three;
    let sees_slices = is_deep && view.shape != ViewShape::Three && reader != Reader::Target;
    let kind = match (view.shape, reader) {
        _ if is_deep && !sees_slices => shape::THREE,
        _ if plane.tile == Tile::Line => shape::ONE,
        (ViewShape::Cube, Reader::Sampler) => shape::CUBE,
        _ => shape::TWO,
    };
    let layers = view.layers.max(1);
    let (first, deep, extent) = match kind {
        shape::THREE => {
            let all = description.size[2];
            match reader {
                Reader::Sampler => (0, all, all),
                _ => (view.first_layer, all, layers.min(all)),
            }
        }
        shape::CUBE => (view.first_layer, layers / 6, layers / 6),
        _ if seen.is_alone => (0, 1, 1),
        _ => (view.first_layer, layers, layers),
    };
    let (level, levels) = match (seen.is_alone, reader) {
        (true, _) => (0, 0),
        (false, Reader::Target) => (0, view.first_level),
        (false, _) => (view.first_level, view.levels.max(1) - 1),
    };
    let samples = description.samples.max(1).ilog2();
    let is_depth = description.format.is_depth_or_stencil();
    let is_side_by_side = is_depth && samples > 0;
    let is_early = generation <= Generation::Gfx12;
    let row = match (plane.tile, is_early) {
        (Tile::Line, true) => 0,
        _ => plane.row_bytes - 1,
    };
    let [halign, valign] = plane.alignment;
    let [low, high] = halves(seen.address + plane.starts_at);
    let mut words = [0; SURFACE_WORDS];
    const EVERY_SIDE: u32 = 0x3F;
    const IS_ARRAY: u32 = 1 << 28;
    let sides = if kind == shape::CUBE { EVERY_SIDE } else { 0 };
    let array = if kind == shape::THREE { 0 } else { IS_ARRAY };
    words[0] = sides
        | plane.tile.code() << 12
        | halign << 14
        | valign << 16
        | code << 18
        | array
        | kind << 29;
    let blends_in_fixed = matches!(generation, Generation::Gfx11 | Generation::Gfx12);
    words[1] = plane.layer_rows >> 2 | kinds.of(view) << 24 | u32::from(blends_in_fixed) << 31;
    let [across, down] = seen.size;
    let is_depth_twelve = is_depth && generation >= Generation::Gfx12;
    words[2] = across - 1 | (down - 1) << 16 | u32::from(is_depth_twelve) << 31;
    words[3] = row | (deep.max(1) - 1) << 21;
    words[4] =
        samples << 3 | u32::from(is_side_by_side) << 6 | (extent.max(1) - 1) << 7 | first << 18;
    words[5] = levels | level << 4 | NO_SHARED_TILE | near_cache(generation) | seen.place;
    let least = match samples {
        0 => fixed(view.least_level.get(), 14.0),
        _ => 0,
    };
    words[7] = least | channels(view, format.order, reader);
    words[8] = low;
    words[9] = high;
    Some(words)
}

/// A number of levels with eight bits after the point.
fn fixed(value: f32, most: f32) -> u32 {
    (value.clamp(0.0, most) * 256.0) as u32
}

/// `count` elements one after another, as the sizes of a state.
fn write_count(words: &mut [u32; SURFACE_WORDS], count: u32) {
    let last = count - 1;
    words[2] = last & 0x7F | (last >> 7 & 0x3FFF) << 16;
    words[3] |= (last >> 21) << 21;
}

/// Texels in memory in one row.
pub(super) fn texel_words(
    view: &BufferView,
    is_written: bool,
    generation: Generation,
    kinds: MemoryKinds,
) -> Option<[u32; SURFACE_WORDS]> {
    const MOST_TEXELS: u32 = 1 << 27;
    let format = surface_format(view.format, false, generation)?;
    if view.texels == 0 || is_written && !format.is_written {
        return None;
    }
    let code = match is_written {
        true => written_code(view.format, format.code, generation),
        false => format.code,
    };
    let mut words = [0; SURFACE_WORDS];
    words[0] = buffer_alignment(generation) | code << 18 | shape::BUFFER << 29;
    words[1] = kinds.usual() << 24;
    words[3] = view.format.bytes() - 1;
    write_count(&mut words, view.texels.min(MOST_TEXELS));
    words[5] = near_cache(generation);
    let sources = crate::image::AS_IT_IS.map(|source| source_code(format.order.place(source)));
    let [red, green, blue, alpha] = sources;
    words[7] = alpha << 16 | blue << 19 | green << 22 | red << 25;
    [words[8], words[9]] = halves(view.address);
    Some(words)
}

fn buffer_alignment(generation: Generation) -> u32 {
    let across = match generation >= Generation::Gfx12Half {
        true => 3,
        false => 1,
    };
    across << 14 | 1 << 16
}

/// The scratch memory of all threads, since Arc.
pub(super) fn scratch_words(
    address: u64,
    thread_bytes: u32,
    threads: u32,
    generation: Generation,
    kinds: MemoryKinds,
) -> [u32; SURFACE_WORDS] {
    let mut words = [0; SURFACE_WORDS];
    words[0] = buffer_alignment(generation) | BYTES << 18 | shape::SCRATCH << 29;
    words[1] = kinds.usual() << 24;
    words[3] = thread_bytes - 1;
    write_count(&mut words, threads);
    words[5] = near_cache(generation);
    [words[8], words[9]] = halves(address);
    words
}

/// A target that isn't there, of the size of those that are.
pub(super) fn no_target_words([across, down]: [u32; 2], layers: u32) -> [u32; SURFACE_WORDS] {
    let last = layers.max(1) - 1;
    let mut words = [0; SURFACE_WORDS];
    words[0] = Tile::Four.code() << 12 | WORDS << 18 | shape::NOTHING << 29;
    words[2] = across.max(1) - 1 | (down.max(1) - 1) << 16;
    words[3] = last << 21;
    words[4] = last << 7;
    words
}

fn beyond_code(beyond: Beyond) -> u32 {
    match beyond {
        Beyond::Repeat => 0,
        Beyond::RepeatMirrored => 1,
        Beyond::Side => 2,
        Beyond::Border => 4,
        Beyond::MirroredOnce => 5,
        Beyond::SideAndBorder => 6,
    }
}

/// How a compared texel passes: the GPU asks the opposite question the other way round.
const fn shadow_code(compare: Compare) -> u32 {
    match compare {
        Compare::Never => 0,
        Compare::Always => 1,
        Compare::LessOrEqual => 2,
        Compare::NotEqual => 3,
        Compare::Less => 4,
        Compare::GreaterOrEqual => 5,
        Compare::Equal => 6,
        Compare::Greater => 7,
    }
}

/// The colour beyond an image's sides as a shader sees it.
pub(super) const fn border_words(border: BorderColour) -> [u32; 4] {
    const ONE: u32 = 1.0f32.to_bits();
    match border {
        BorderColour::Transparent => [0; 4],
        BorderColour::Black => [0, 0, 0, ONE],
        BorderColour::White => [ONE; 4],
        BorderColour::Own(colour) => colour,
    }
}

/// A sampler's state; `border` is where its colour is among the states.
pub(super) fn sampler_words(
    sampler: &Sampler,
    border: u32,
    generation: Generation,
) -> [u32; SAMPLER_WORDS] {
    const MOST_LEVEL: f32 = 14.0;
    const CLAMPS_FIRST: u32 = 2 << 27;
    const KEEPS_COARSE: u32 = 1 << 30;
    let has_anisotropy = sampler.anisotropy > 1;
    let filter = |own: Filter| match (own, has_anisotropy) {
        (_, true) => 2,
        (Filter::Linear, false) => 1,
        (Filter::Nearest, false) => 0,
    };
    let between = match (sampler.has_no_levels, sampler.between_levels) {
        (true, _) => 0,
        (false, Filter::Nearest) => 1,
        (false, Filter::Linear) => 3,
    };
    let bias = (sampler.level_bias.get().clamp(-16.0, 15.996) * 256.0) as i32 as u32 & 0x1FFF;
    let knows_coarse = generation >= Generation::Gfx11 && generation < Generation::Xe2;
    let first = u32::from(has_anisotropy)
        | bias << 1
        | filter(sampler.smaller) << 14
        | filter(sampler.larger) << 17
        | between << 20
        | CLAMPS_FIRST
        | if knows_coarse { KEEPS_COARSE } else { 0 };
    let least = sampler.least_level.get();
    let most = match sampler.has_no_levels {
        true => least,
        false => sampler.most_level.get(),
    };
    let compare = shadow_code(sampler.compare.unwrap_or(Compare::Never));
    let second = u32::from(sampler.is_seamless)
        | compare << 1
        | fixed(most, MOST_LEVEL) << 8
        | fixed(least, MOST_LEVEL) << 20;
    const ROUNDS_SMALLER: u32 = 1 << 13 | 1 << 15 | 1 << 17;
    const ROUNDS_LARGER: u32 = 1 << 14 | 1 << 16 | 1 << 18;
    let rounds = |own: Filter, bits: u32| match own {
        Filter::Linear => bits,
        Filter::Nearest => 0,
    };
    let reduction = match sampler.reduction {
        Reduction::Average => 0,
        Reduction::Least => 1 << 9 | 2 << 22,
        Reduction::Most => 1 << 9 | 3 << 22,
    };
    let [across, down, deep] = sampler.beyond.map(beyond_code);
    let steps = (sampler.anisotropy.clamp(2, 16) - 2) / 2;
    let last = deep
        | down << 3
        | across << 6
        | reduction
        | u32::from(sampler.counts_texels) << 10
        | rounds(sampler.smaller, ROUNDS_SMALLER)
        | rounds(sampler.larger, ROUNDS_LARGER)
        | steps << 19;
    [first, second, border, last]
}

#[cfg(test)]
mod tests {
    use super::super::layout::layout_of;
    use super::*;
    use crate::format::Format;
    use crate::image::{Float, Image, ImageDescription, Tiling};

    const KINDS: MemoryKinds = MemoryKinds {
        cached: 2,
        shown: 5,
    };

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
    fn an_image_s_state_says_its_size_and_place() {
        for generation in [Generation::Gfx9, Generation::Gfx12, Generation::Xe2] {
            let own = view(Format::Bgra8Unorm, [1920, 1080, 1], 11, generation);
            let words = image_words(&own, Reader::Sampler, generation, KINDS).unwrap();
            assert_eq!(words[0] >> 29, shape::TWO);
            assert_eq!(words[0] >> 18 & 0x1FF, 192);
            assert_eq!(words[0] >> 12 & 3, 3);
            assert_eq!(words[1] >> 24 & 0x7F, 4);
            assert_eq!(words[2], 1919 | 1079 << 16);
            assert_eq!(words[5] & 0xFF, 10);
            assert_eq!(words[7] >> 16, 7 | 6 << 3 | 5 << 6 | 4 << 9);
            assert_eq!(words[8..10], [0x3456_0000, 0x12]);
        }
    }

    #[test]
    fn a_target_is_one_level() {
        let generation = Generation::Gfx11;
        let own = view(Format::Rgba16Float, [64, 32, 1], 7, generation).part(3, 0);
        let words = image_words(&own, Reader::Target, generation, KINDS).unwrap();
        assert_eq!(words[5] & 0xFF, 3);
        assert_eq!(words[4], 0);
        let read = image_words(&own, Reader::Sampler, generation, KINDS).unwrap();
        assert_eq!(read[5] & 0xFF, 3 << 4);
        let blocks = view(Format::Bc1RgbUnorm, [64, 64, 1], 1, generation);
        assert_eq!(
            image_words(&blocks, Reader::Target, generation, KINDS),
            None
        );
    }

    #[test]
    fn later_levels_of_blocks_are_images_of_their_own() {
        let generation = Generation::Gfx9;
        let mut own = view(Format::Bc3Unorm, [100, 100, 1], 4, generation).part(2, 0);
        own.format = Format::Rgba32Uint;
        let words = image_words(&own, Reader::Target, generation, KINDS).unwrap();
        assert_eq!(words[2], 6 | 6 << 16);
        assert_eq!(words[5] & 0xFF, 0);
        let rows = 28;
        let across = 16 * 16;
        assert_eq!(words[8], 0x3456_0000 + across / 128 * 4096);
        assert_eq!(words[5] >> 21 & 7, rows / 4);
    }

    #[test]
    fn a_stencil_is_read_from_its_own_place() {
        let generation = Generation::Gfx12;
        let mut own = view(Format::D32FloatS8Uint, [256, 256, 1], 1, generation);
        own.aspect = Aspect::Stencil;
        let words = image_words(&own, Reader::Sampler, generation, KINDS).unwrap();
        assert_eq!(words[0] >> 18 & 0x1FF, 323);
        assert_eq!(words[8], 0x3456_0000 + (4 << 16));
        assert_eq!(words[2] >> 31, 1);
    }

    #[test]
    fn buffers_split_their_count() {
        let own = BufferView {
            address: 0x1000,
            format: Format::Rgba32Float,
            texels: (1 << 21) + 129,
        };
        let words = texel_words(&own, false, Generation::Gfx9, KINDS).unwrap();
        assert_eq!(words[2], 1 << 16);
        assert_eq!(words[3], 15 | 1 << 21);
        let empty = BufferView { texels: 0, ..own };
        assert_eq!(texel_words(&empty, false, Generation::Gfx9, KINDS), None);
    }

    #[test]
    fn samplers_say_how_levels_and_sides_are_taken() {
        let sampler = Sampler {
            larger: Filter::Linear,
            smaller: Filter::Linear,
            between_levels: Filter::Linear,
            anisotropy: 16,
            level_bias: Float::of(-1.0),
            compare: Some(Compare::Less),
            ..Sampler::default()
        };
        let words = sampler_words(&sampler, 0x40, Generation::Gfx9);
        assert_eq!(words[0] >> 1 & 0x1FFF, 0x1F00);
        assert_eq!(words[0] >> 14 & 0x3F, 2 | 2 << 3);
        assert_eq!(words[0] >> 20 & 3, 3);
        assert_eq!(words[1] >> 1 & 7, 4);
        assert_eq!(words[1] >> 8 & 0xFFF, 14 << 8);
        assert_eq!(words[2], 0x40);
        assert_eq!(words[3] & 0x1FF, 2 | 2 << 3 | 2 << 6);
        assert_eq!(words[3] >> 19 & 7, 7);
    }
}
