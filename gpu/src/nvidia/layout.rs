//! How images lie in memory: in blocks of tiles of 64 bytes by 8 rows, 2 to the power of
//! something of them on each other and behind each other, and levels one after another in every
//! layer; or in rows.

use super::formats::{ROWS, page_kind, texel_format};
use crate::format::Format;
use crate::image::{
    Dimension, ImageDescription, ImageLayout, ImageUse, LINEAR_MODIFIER, LevelPlace, MOST_LEVELS,
    Tiling,
};

const TILE_BYTES: u32 = 64;
const TILE_ROWS: u32 = 8;
const ROW_ALIGNMENT: u32 = 256;
const PAGE: u64 = 4096;
const SPARSE_BLOCK: u64 = 64 << 10;
const MOST_SIDE: u32 = 16384;

/// How many tiles a block has across, down and deep, as powers of two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Block {
    pub across: u32,
    pub down: u32,
    pub deep: u32,
}

impl Block {
    const fn bytes(self) -> u64 {
        ((TILE_BYTES * TILE_ROWS) as u64) << (self.across + self.down + self.deep)
    }

    const fn size(self) -> [u32; 3] {
        [
            TILE_BYTES << self.across,
            TILE_ROWS << self.down,
            1 << self.deep,
        ]
    }

    /// The block of a level of so many bytes, rows and slices: no larger than the level needs.
    fn for_level(self, level: [u32; 3]) -> Self {
        let own = self.size();
        let is_small = level.iter().zip(own).any(|(&side, block)| side < block);
        let needed = |tiles: u32| tiles.next_power_of_two().ilog2();
        Self {
            across: if is_small { 0 } else { self.across },
            down: self.down.min(needed(level[1].div_ceil(TILE_ROWS))),
            deep: self.deep.min(needed(level[2])),
        }
    }

    const fn packed(self) -> u64 {
        (self.across | self.down << 8 | self.deep << 16) as u64
    }

    const fn unpacked(own: u64) -> Self {
        let part = |shift: u32| (own >> shift) as u32 & 0xFF;
        Self {
            across: part(0),
            down: part(8),
            deep: part(16),
        }
    }
}

/// The samples of a pixel across and down.
pub(super) const fn sample_grid(samples: u32) -> [u32; 2] {
    match samples {
        0 | 1 => [1, 1],
        2 => [2, 1],
        4 => [2, 2],
        _ => [4, 2],
    }
}

/// What the hardware calls the samples of a pixel.
pub(super) const fn sample_code(samples: u32) -> u32 {
    match samples {
        0 | 1 => 0,
        2 => 5,
        4 => 2,
        _ => 4,
    }
}

/// The bytes, rows and slices of a level.
fn level_extent(image: &ImageDescription, level: u32) -> [u32; 3] {
    let [across, down, deep] = image.level_blocks(level);
    let [grid_across, grid_down] = sample_grid(image.samples);
    [
        across * grid_across * image.format.bytes(),
        down * grid_down,
        deep,
    ]
}

const VENDOR: u64 = 0x03 << 56;
const IS_BLOCKS: u64 = 0x10;
const GENERIC_KIND: u64 = 6 << 12;
const SINCE_TURING: u64 = 2 << 20;
const IN_CARDS: u64 = 1 << 22;
const HEIGHT: u64 = 0xF;
const TILES: u64 = VENDOR | IN_CARDS | SINCE_TURING | GENERIC_KIND | IS_BLOCKS;
const MOST_HEIGHT: u32 = 5;

/// The names for sharing of images in blocks, the largest blocks first.
pub(super) fn modifiers() -> impl Iterator<Item = u64> {
    (0..=MOST_HEIGHT)
        .rev()
        .map(|height| TILES | u64::from(height))
}

fn block_of_modifier(modifier: u64) -> Option<Block> {
    let down = (modifier & HEIGHT) as u32;
    let is_ours = modifier & !HEIGHT == TILES && down <= MOST_HEIGHT;
    is_ours.then_some(Block {
        down,
        ..Block::default()
    })
}

/// The block of an image whose memory comes piece by piece: always 64 KB.
fn sparse_block(image: &ImageDescription) -> Block {
    let order = image.format.bytes().ilog2();
    match image.dimension {
        Dimension::Three => Block {
            across: [0, 0, 1, 2, 2][order as usize],
            down: [2, 2, 2, 1, 1][order as usize],
            deep: [5, 5, 4, 4, 4][order as usize],
        },
        _ => Block {
            across: [2, 3, 3, 4, 4][order as usize],
            down: [5, 4, 4, 3, 3][order as usize],
            deep: 0,
        },
    }
}

fn usual_block(image: &ImageDescription) -> Block {
    let [_, rows, _] = level_extent(image, 0);
    let deep = image.size[2];
    match image.dimension {
        Dimension::One => Block::default(),
        Dimension::Two => Block {
            down: match rows {
                86.. => 4,
                43.. => 3,
                22.. => 2,
                11.. => 1,
                _ => 0,
            },
            ..Block::default()
        },
        Dimension::Three => {
            let as_layers = ImageUse::SLICES | ImageUse::COLOUR_TARGET;
            let is_flat = image.uses.has_any(as_layers);
            Block {
                down: if is_flat { 4 } else { 0 },
                deep: match deep {
                    _ if is_flat => 0,
                    11.. => 4,
                    6.. => 3,
                    3.. => 2,
                    2 => 1,
                    _ => 0,
                },
                across: 0,
            }
        }
    }
}

/// Whether an image is in rows rather than in blocks.
pub(super) const fn is_in_rows(layout: &ImageLayout) -> bool {
    layout.own[1] == 0
}

/// The kind of pages that an image is seen through.
pub(super) const fn kind_of(format: Format, layout: &ImageLayout) -> usize {
    match is_in_rows(layout) {
        true => ROWS,
        false => page_kind(format),
    }
}

/// The blocks of a level.
pub(super) fn block_of(image: &ImageDescription, layout: &ImageLayout, level: u32) -> Block {
    Block::unpacked(layout.own[0]).for_level(level_extent(image, level))
}

/// The rows of a level, with those of its samples.
pub(super) fn level_rows(image: &ImageDescription, level: u32) -> u32 {
    level_extent(image, level)[1]
}

/// Where everything of an image lies, or none where the GPU has no such image.
pub(super) fn layout_of(image: &ImageDescription) -> Option<ImageLayout> {
    texel_format(image.format, !image.format.has_depth())?;
    let is_depth = image.format.is_depth_or_stencil();
    let is_flat = image.dimension == Dimension::Two && image.layers <= 1;
    let is_simple = is_flat && image.levels <= 1 && image.samples <= 1;
    let is_sparse = image.uses.has_any(ImageUse::SPARSE);
    let is_known = image
        .size
        .iter()
        .all(|&side| (1..=MOST_SIDE).contains(&side))
        && image.levels as usize <= MOST_LEVELS
        && matches!(image.samples, 0 | 1 | 2 | 4 | 8)
        && (image.samples <= 1 || image.dimension == Dimension::Two && image.levels <= 1);
    if !is_known {
        return None;
    }
    let (block, modifier) = match image.tiling {
        Tiling::Rows | Tiling::Modifier(LINEAR_MODIFIER) => {
            let can_be = is_simple && !is_depth && !is_sparse;
            return can_be
                .then(|| ImageLayout::rows(image, ROW_ALIGNMENT, u64::from(ROW_ALIGNMENT)));
        }
        Tiling::Modifier(modifier) => {
            let own = block_of_modifier(modifier).filter(|_| is_simple && !is_depth)?;
            (own, modifier)
        }
        Tiling::Best if is_sparse => (sparse_block(image), crate::image::NO_MODIFIER),
        Tiling::Best => (usual_block(image), crate::image::NO_MODIFIER),
    };
    let mut levels = [LevelPlace::default(); MOST_LEVELS];
    let mut end = 0;
    for (level, place) in (0..image.levels.max(1)).zip(&mut levels) {
        let extent = level_extent(image, level);
        let [across, down, deep] = block.for_level(extent).size();
        let row_bytes = extent[0].next_multiple_of(across);
        let slice_bytes = u64::from(row_bytes) * u64::from(extent[1].next_multiple_of(down));
        *place = LevelPlace {
            offset: end,
            row_bytes,
            slice_bytes,
        };
        end += slice_bytes * u64::from(extent[2].next_multiple_of(deep));
    }
    let first = block.for_level(level_extent(image, 0)).bytes();
    let layer_bytes = end.next_multiple_of(first);
    let least = if is_sparse { SPARSE_BLOCK } else { PAGE };
    let alignment = first.max(least);
    let all = layer_bytes * u64::from(image.layers.max(1));
    Some(ImageLayout {
        bytes: all.next_multiple_of(alignment),
        alignment,
        layer_bytes,
        levels,
        modifier,
        own: [block.packed(), 1, 0, 0, 0, 0],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(size: [u32; 3], format: Format) -> ImageDescription {
        ImageDescription {
            dimension: match size[2] {
                1 => Dimension::Two,
                _ => Dimension::Three,
            },
            format,
            size,
            levels: 1,
            layers: 1,
            samples: 1,
            uses: ImageUse::SAMPLED,
            tiling: Tiling::Best,
        }
    }

    #[test]
    fn blocks_get_smaller_with_the_levels() {
        let own = ImageDescription {
            levels: 9,
            layers: 2,
            ..image([256, 256, 1], Format::Rgba8Unorm)
        };
        let layout = layout_of(&own).unwrap();
        let down = |level| block_of(&own, &layout, level).down;
        assert_eq!([0, 1, 2, 3, 4, 5].map(down), [4, 4, 3, 2, 1, 0]);
        assert_eq!(layout.levels[0].row_bytes, 1024);
        assert_eq!(layout.levels[1].offset, 256 << 10);
        assert_eq!(layout.levels[8].row_bytes, 64);
        assert!(layout.layer_bytes.is_multiple_of(8192));
        assert_eq!(layout.bytes, layout.layer_bytes * 2);
    }

    #[test]
    fn samples_lie_side_by_side() {
        let own = ImageDescription {
            samples: 8,
            ..image([100, 50, 1], Format::R32Float)
        };
        let layout = layout_of(&own).unwrap();
        assert_eq!(layout.levels[0].row_bytes, 1600);
        assert_eq!(level_rows(&own, 0), 100);
        let deep = image([64, 64, 32], Format::R8Unorm);
        let layout = layout_of(&deep).unwrap();
        assert_eq!(block_of(&deep, &layout, 0).deep, 4);
        assert_eq!(layout.bytes, 64 * 64 * 32);
    }

    #[test]
    fn sparse_blocks_are_64_kilobytes() {
        for format in [
            Format::R8Unorm,
            Format::R16Float,
            Format::R32Float,
            Format::Rg32Float,
            Format::Rgba32Float,
        ] {
            for size in [[1024, 1024, 1], [256, 256, 64]] {
                assert_eq!(sparse_block(&image(size, format)).bytes(), SPARSE_BLOCK);
            }
        }
    }

    #[test]
    fn modifiers_say_how_high_blocks_are() {
        let names: Vec<u64> = modifiers().collect();
        assert_eq!(names[0], 0x0300_0000_0060_6015);
        let own = ImageDescription {
            tiling: Tiling::Modifier(names[2]),
            ..image([1920, 1080, 1], Format::Bgra8Unorm)
        };
        let layout = layout_of(&own).unwrap();
        assert_eq!(block_of(&own, &layout, 0).down, 3);
        assert_eq!(layout.modifier, names[2]);
        let rows = ImageDescription {
            tiling: Tiling::Rows,
            ..own
        };
        let layout = layout_of(&rows).unwrap();
        assert!(is_in_rows(&layout));
        assert_eq!(layout.levels[0].row_bytes, 7680);
        let foreign = ImageDescription {
            tiling: Tiling::Modifier(0x0100_0000_0000_0001),
            ..own
        };
        assert_eq!(layout_of(&foreign), None);
    }
}
