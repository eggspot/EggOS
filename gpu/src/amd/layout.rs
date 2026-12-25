//! How images lie in memory for AMD's GPUs: in blocks of 64 KB, inside which the GPU puts
//! texels in an order of its own, or in rows. The GPU works out where each level is, so what
//! counts here is that the sizes are the same as those it expects. Levels that are small enough
//! share the last block. A depth and its stencil lie apart.

use crate::image::{
    Dimension, ImageDescription, ImageLayout, ImageUse, LINEAR_MODIFIER, LevelPlace, MOST_LEVELS,
    NO_MODIFIER, Tiling,
};
use eggos_shader_compiler::amd::Generation;

/// The numbers in an image's layout that are the driver's own.
pub(super) mod own {
    /// How texels lie in a block, for colours or depths, and for stencils.
    pub(crate) const ORDER: usize = 0;
    pub(crate) const STENCIL_ORDER: usize = 1;
    /// Where the stencil starts.
    pub(crate) const STENCIL_AT: usize = 2;
    /// What Vega wants to know of the pitch, for both.
    pub(crate) const PITCH: usize = 3;
    pub(crate) const STENCIL_PITCH: usize = 4;
}

const BLOCK_BYTES: u64 = 64 << 10;
const BLOCK_BITS: u32 = 16;
const ROW_ALIGNMENT: u32 = 256;

/// The orders of texels, by the hardware's numbers.
mod order {
    pub(super) const ROWS: u32 = 0;
    pub(super) const DEPTH: u32 = 24;
    pub(super) const STANDARD: u32 = 25;
    pub(super) const BEST: u32 = 27;
    /// Since RDNA 4, for images of two axes and of three.
    pub(super) const FLAT_TWELVE: u32 = 3;
    pub(super) const DEEP_TWELVE: u32 = 6;
}

/// A part of an image, colours or depths or stencils, as it lies in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Plane {
    order: u32,
    bytes: u64,
    layer_bytes: u64,
    /// The pitch of the levels together, less one, as Vega's descriptors have it.
    pitch: u32,
}

/// The size of a block in elements: across, down and deep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Block([u32; 3]);

impl Block {
    /// A block whose texels lie in planes.
    fn flat(element_bytes: u32, samples: u32) -> Self {
        let samples = samples.max(1).ilog2();
        let elements = BLOCK_BITS - element_bytes.ilog2() - samples;
        let is_wide = samples & 1 == 0;
        let across = (elements + u32::from(is_wide)) / 2;
        Self([1 << across, 1 << (elements - across), 1])
    }

    fn deep(element_bytes: u32) -> Self {
        Self(match element_bytes {
            1 => [64, 32, 32],
            2 => [32, 32, 32],
            4 => [32, 32, 16],
            8 => [32, 16, 16],
            _ => [16, 16, 16],
        })
    }

    const fn is_deep(self) -> bool {
        self.0[2] > 1
    }

    /// Whether a level, with those after it, fits in the block that the small ones share.
    fn holds(self, size: [u32; 3], levels_left: u32) -> bool {
        const MOST_FLAT: u32 = 12;
        const MOST_DEEP: u32 = 10;
        let [across, down, deep] = self.0;
        let most = if self.is_deep() { MOST_DEEP } else { MOST_FLAT };
        let fits_deep = !self.is_deep() || size[2] <= deep;
        size[0] <= across / 2 && size[1] <= down && fits_deep && levels_left <= most
    }
}

const fn aligned(size: [u32; 3], block: Block) -> [u32; 3] {
    [
        size[0].next_multiple_of(block.0[0]),
        size[1].next_multiple_of(block.0[1]),
        size[2].next_multiple_of(block.0[2]),
    ]
}

const fn halved(blocks: u32) -> u32 {
    blocks.div_ceil(2)
}

/// Vega puts all levels in one rectangle: the second below the first, or beside it where the
/// first is taller than wide, and the others next to the second.
fn vega_rectangle(
    size: [u32; 3],
    block: Block,
    first_shared: u32,
    levels: u32,
) -> ([u32; 2], bool) {
    let [mut across, mut down, _] = aligned(size, block);
    if levels <= 1 {
        return ([across, down], false);
    }
    let last = first_shared.min(levels - 1);
    if last == 0 {
        return ([across, down], true);
    }
    let blocks = [across / block.0[0], down / block.0[1]];
    let room = |count: u32| {
        let own = halved(count);
        if own == 1 && last > 2 { 2 } else { own }
    };
    let is_tall = blocks[0] < blocks[1] && !block.is_deep()
        || block.is_deep() && blocks[1] > blocks[0] && blocks[1] >= size[2].div_ceil(block.0[2]);
    match is_tall {
        true => across += room(blocks[0]) * block.0[0],
        false => down += room(blocks[1]) * block.0[1],
    }
    ([across, down], !is_tall)
}

fn level_blocks(image: &ImageDescription, level: u32) -> [u32; 3] {
    let own = image.format.layout().block;
    let [across, down, deep] = image.size;
    let half = |size: u32| (size >> level).max(1);
    let blocks = [across.div_ceil(own[0]), down.div_ceil(own[1])];
    let is_deep = image.dimension == Dimension::Three;
    let deep = if is_deep { half(deep) } else { 1 };
    [half(blocks[0]), half(blocks[1]), deep]
}

fn plane(
    image: &ImageDescription,
    element_bytes: u32,
    order: u32,
    block: Block,
    generation: Generation,
) -> Plane {
    let samples = image.samples.max(1);
    let mut slice = 0u64;
    let mut first_shared = image.levels;
    for level in 0..image.levels {
        let size = level_blocks(image, level);
        let left = image.levels - level;
        if image.levels > 1 && block.holds(size, left) {
            first_shared = level;
            slice += BLOCK_BYTES / u64::from(block.0[2]);
            break;
        }
        let [across, down, _] = aligned(size, block);
        slice += u64::from(across) * u64::from(down) * u64::from(element_bytes * samples);
    }
    let first = level_blocks(image, 0);
    let ([across, down], is_height) = vega_rectangle(first, block, first_shared, image.levels);
    if generation == Generation::Gfx9 {
        slice = u64::from(across) * u64::from(down) * u64::from(element_bytes * samples);
    }
    let slices = match image.dimension {
        Dimension::Three => first[2].next_multiple_of(block.0[2]),
        _ => image.layers.max(1),
    };
    Plane {
        order,
        bytes: slice * u64::from(slices),
        layer_bytes: slice,
        pitch: if is_height { down - 1 } else { across - 1 },
    }
}

/// How an image lies, or `None` where the GPU can't have it.
pub(super) fn layout_of(image: &ImageDescription, generation: Generation) -> Option<ImageLayout> {
    let format = image.format;
    let bytes = format.bytes();
    let is_whole_size = bytes.is_power_of_two() || format == crate::format::Format::D32FloatS8Uint;
    let has_rows = match image.tiling {
        Tiling::Rows | Tiling::Modifier(LINEAR_MODIFIER) => true,
        Tiling::Best => !is_whole_size,
        Tiling::Modifier(_) => return None,
    };
    if has_rows {
        let is_simple = image.levels == 1
            && image.samples <= 1
            && !format.is_depth_or_stencil()
            && image.dimension != Dimension::Three;
        return is_simple.then(|| ImageLayout::rows(image, ROW_ALIGNMENT, ROW_ALIGNMENT.into()));
    }
    let is_deep = image.dimension == Dimension::Three;
    let is_depth = image.uses.has(ImageUse::DEPTH_TARGET) || format.is_depth_or_stencil();
    let is_drawn = image.uses.has(ImageUse::COLOUR_TARGET) || image.uses.has(ImageUse::SLICES);
    let is_thick = is_deep && (generation == Generation::Gfx12 || !is_drawn);
    let order = match generation {
        Generation::Gfx12 if is_deep => order::DEEP_TWELVE,
        Generation::Gfx12 => order::FLAT_TWELVE,
        _ if is_depth => order::DEPTH,
        Generation::Gfx9 => order::STANDARD,
        _ if is_thick => order::STANDARD,
        _ => order::BEST,
    };
    let is_thick = is_thick || is_deep && generation == Generation::Gfx9;
    let part = |element_bytes: u32| {
        let block = match is_thick {
            true => Block::deep(element_bytes),
            false => Block::flat(element_bytes, image.samples),
        };
        plane(image, element_bytes, order, block, generation)
    };
    let first = match (format.has_depth(), format.has_stencil()) {
        (true, true) => 4,
        _ => bytes,
    };
    let main = part(first);
    let mut own = [0; 6];
    own[own::ORDER] = main.order.into();
    own[own::PITCH] = main.pitch.into();
    let mut all = main.bytes;
    if format.has_stencil() {
        let stencil = match format.has_depth() {
            true => part(1),
            false => main,
        };
        let starts_at = if format.has_depth() { main.bytes } else { 0 };
        own[own::STENCIL_ORDER] = stencil.order.into();
        own[own::STENCIL_AT] = starts_at;
        own[own::STENCIL_PITCH] = stencil.pitch.into();
        all = starts_at + stencil.bytes;
    }
    Some(ImageLayout {
        bytes: all.next_multiple_of(BLOCK_BYTES),
        alignment: BLOCK_BYTES,
        layer_bytes: main.layer_bytes,
        levels: [LevelPlace::default(); MOST_LEVELS],
        modifier: NO_MODIFIER,
        own,
    })
}

/// Whether an image lies in rows.
pub(super) fn is_in_rows(layout: &ImageLayout) -> bool {
    layout.own[own::ORDER] == u64::from(order::ROWS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::Format;

    fn image(format: Format, size: [u32; 3], levels: u32) -> ImageDescription {
        ImageDescription {
            dimension: if size[2] > 1 {
                Dimension::Three
            } else {
                Dimension::Two
            },
            format,
            size,
            levels,
            layers: 1,
            samples: 1,
            uses: ImageUse::SAMPLED,
            tiling: Tiling::Best,
        }
    }

    fn bytes(image: &ImageDescription, generation: Generation) -> u64 {
        layout_of(image, generation).unwrap().bytes
    }

    #[test]
    fn blocks_have_their_shapes() {
        assert_eq!(Block::flat(1, 1).0, [256, 256, 1]);
        assert_eq!(Block::flat(2, 1).0, [256, 128, 1]);
        assert_eq!(Block::flat(4, 1).0, [128, 128, 1]);
        assert_eq!(Block::flat(8, 1).0, [128, 64, 1]);
        assert_eq!(Block::flat(16, 1).0, [64, 64, 1]);
        assert_eq!(Block::flat(4, 2).0, [64, 128, 1]);
        assert_eq!(Block::flat(4, 4).0, [64, 64, 1]);
        assert_eq!(Block::flat(4, 8).0, [32, 64, 1]);
    }

    #[test]
    fn small_levels_share_the_last_block() {
        let own = image(Format::Rgba8Unorm, [256, 256, 1], 9);
        assert_eq!(bytes(&own, Generation::Gfx10), (4 + 1 + 1) * BLOCK_BYTES);
        let single = image(Format::Rgba8Unorm, [256, 256, 1], 1);
        assert_eq!(bytes(&single, Generation::Gfx10), 4 * BLOCK_BYTES);
        let small = image(Format::Rgba8Unorm, [64, 64, 1], 7);
        assert_eq!(bytes(&small, Generation::Gfx12), BLOCK_BYTES);
    }

    #[test]
    fn vega_has_all_levels_in_a_rectangle() {
        let wide = image(Format::Rgba8Unorm, [512, 256, 1], 10);
        let own = layout_of(&wide, Generation::Gfx9).unwrap();
        assert_eq!(own.bytes, 4 * 4 * BLOCK_BYTES);
        assert_eq!(own.own[own::PITCH], 4 * 128 - 1);
        let tall = image(Format::Rgba8Unorm, [256, 512, 1], 10);
        let own = layout_of(&tall, Generation::Gfx9).unwrap();
        assert_eq!(own.own[own::PITCH], 3 * 128 - 1);
        assert_eq!(own.bytes, 4 * 3 * BLOCK_BYTES);
    }

    #[test]
    fn a_stencil_lies_after_its_depth() {
        let both = image(Format::D32FloatS8Uint, [256, 256, 1], 1);
        let own = layout_of(&both, Generation::Gfx11).unwrap();
        assert_eq!(own.own[own::STENCIL_AT], 4 * BLOCK_BYTES);
        assert_eq!(own.bytes, 5 * BLOCK_BYTES);
    }

    #[test]
    fn rows_are_for_simple_images() {
        let mut own = image(Format::Bgra8Unorm, [100, 10, 1], 1);
        own.tiling = Tiling::Rows;
        let layout = layout_of(&own, Generation::Gfx10).unwrap();
        assert!(is_in_rows(&layout));
        assert_eq!(layout.levels[0].row_bytes, 512);
        own.levels = 2;
        assert_eq!(layout_of(&own, Generation::Gfx10), None);
    }

    #[test]
    fn deep_images_have_deep_blocks() {
        let own = image(Format::Rgba8Unorm, [64, 64, 32], 1);
        assert_eq!(bytes(&own, Generation::Gfx10), 8 * BLOCK_BYTES);
    }
}
