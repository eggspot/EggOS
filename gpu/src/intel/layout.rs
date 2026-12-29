//! How images lie in memory for Intel's GPUs. The GPU works out where a texel is from the kind
//! of tiles, the bytes from a row of tiles to the next, the rows from a layer to the next, and
//! what the sizes of levels are rounded up to. The first level is on top, the second below it,
//! and the others below each other to the right of the second. Depths and stencils lie apart.

use crate::format::Format;
use crate::image::{
    Dimension, ImageDescription, ImageLayout, ImageUse, LINEAR_MODIFIER, LevelPlace, MOST_LEVELS,
    NO_MODIFIER, Tiling,
};
use eggos_shader_compiler::intel::Generation;

/// The numbers in an image's layout that are the driver's own.
mod own {
    /// The bytes from a row of tiles to the next, with the kind of the tiles above them.
    pub(super) const PITCH: usize = 0;
    /// The rows from a layer to the next.
    pub(super) const ROWS: usize = 1;
    pub(super) const STENCIL_AT: usize = 2;
    pub(super) const STENCIL_PITCH: usize = 3;
    pub(super) const STENCIL_ROWS: usize = 4;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tile {
    /// Row after row.
    Rows,
    /// Row after row, with all levels of a layer in one row.
    Line,
    /// 4 KB: 128 bytes across and 32 rows, which the GPUs before Arc order in another way.
    Four,
    /// 4 KB of 64 by 64 stencils.
    Stencil,
    /// 64 KB, with all samples of a texel near each other.
    SixtyFour,
}

const TILES: [Tile; 5] = [
    Tile::Rows,
    Tile::Line,
    Tile::Four,
    Tile::Stencil,
    Tile::SixtyFour,
];

impl Tile {
    /// The number for it in the state of a surface.
    pub(super) const fn code(self) -> u32 {
        match self {
            Self::Rows | Self::Line => 0,
            Self::Stencil | Self::SixtyFour => 1,
            Self::Four => 3,
        }
    }
}

/// The colours, depths or stencils of an image as they lie in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Plane {
    pub tile: Tile,
    /// What the sizes of levels are rounded up to, across and down, as the state has it.
    pub alignment: [u32; 2],
    pub row_bytes: u32,
    pub layer_rows: u32,
    /// Where it starts in the image.
    pub starts_at: u64,
}

/// A part's size in elements and what goes with it.
struct Shape {
    element_bytes: u32,
    tile: Tile,
    /// In elements.
    alignment: [u32; 2],
    codes: [u32; 2],
    /// How often each side is as large, for samples side by side.
    scale: [u32; 2],
    /// Layers, slices or samples of layers, one after another.
    slices: u32,
}

/// The size of a tile of 64 KB in bytes across, in rows, and in samples.
fn large_tile(element_bytes: u32, samples: u32, is_xe2: bool) -> [u32; 3] {
    let is_wide = element_bytes >= 8;
    let is_byte = element_bytes == 1;
    match (samples, is_xe2) {
        (1, _) if is_wide => [1024, 64, 1],
        (1, _) if is_byte => [256, 256, 1],
        (1, _) => [512, 128, 1],
        (2, true) if element_bytes == 16 => [1024, 32, 2],
        (2, _) if is_wide => [512, 64, 2],
        (2, _) if is_byte => [128, 256, 2],
        (2, _) => [256, 128, 2],
        (4, _) | (_, false) if is_wide => [512, 32, 4],
        (4, _) | (_, false) if is_byte => [128, 128, 4],
        (4, _) | (_, false) => [256, 64, 4],
        (8, _) if element_bytes >= 4 => [256, 32, 8],
        (8, _) => [128, 64, 8],
        (_, _) if element_bytes == 16 => [256, 16, 16],
        (_, _) if is_byte => [64, 64, 16],
        (_, _) => [128, 32, 16],
    }
}

/// The number for a rounding of so many elements across; since Arc it counts in bytes.
const fn across_code(elements: u32, element_bytes: u32, generation: Generation) -> u32 {
    if generation as u8 >= Generation::Gfx12Half as u8 {
        return match elements * element_bytes {
            0..=16 => 0,
            17..=32 => 1,
            33..=64 => 2,
            _ => 3,
        };
    }
    down_code(elements)
}

const fn down_code(elements: u32) -> u32 {
    match elements {
        0..=4 => 1,
        5..=8 => 2,
        _ => 3,
    }
}

fn colour_alignment(format: Format, tile: Tile, generation: Generation) -> [u32; 2] {
    let bytes = format.bytes();
    let is_half = generation >= Generation::Gfx12Half;
    match tile {
        Tile::Line if !is_half => [64, 1],
        Tile::Rows | Tile::Line if is_half && bytes.is_power_of_two() => [128 / bytes, 4],
        _ if format.is_compressed() && !is_half => [4, 4],
        _ if !is_half || !bytes.is_power_of_two() => [16, 4],
        _ if bytes >= 8 => [64 / bytes, 4],
        _ => [32 / bytes, 4],
    }
}

fn depth_alignment(bytes: u32, samples: u32, generation: Generation) -> [u32; 2] {
    match (bytes, generation) {
        (2, Generation::Gfx12) if matches!(samples, 2 | 8) => [16, 4],
        (2, Generation::Gfx12 | Generation::Gfx12Half | Generation::Xe2 | Generation::Xe3) => {
            [8, 8]
        }
        (2, _) => [8, 4],
        (_, Generation::Gfx9Small | Generation::Gfx9 | Generation::Gfx11) => [4, 4],
        _ => [8, 4],
    }
}

/// How samples that lie side by side make an image larger.
const fn sample_scale(samples: u32) -> [u32; 2] {
    match samples {
        0 | 1 => [1, 1],
        2 => [2, 1],
        4 => [2, 2],
        8 => [4, 2],
        _ => [4, 4],
    }
}

/// The size of a level in elements, before it is rounded up.
fn level_size(image: &ImageDescription, level: u32, scale: [u32; 2]) -> [u32; 2] {
    let [across, down, _] = image.level_blocks(level);
    let side = |size: u32, scale: u32| match scale {
        1 => size,
        _ => size.next_multiple_of(2) * scale,
    };
    [side(across, scale[0]), side(down, scale[1])]
}

const fn rounded(size: [u32; 2], alignment: [u32; 2]) -> [u32; 2] {
    [
        size[0].next_multiple_of(alignment[0]),
        size[1].next_multiple_of(alignment[1]),
    ]
}

/// The size of all levels of a layer together, in elements.
fn layer_size(image: &ImageDescription, shape: &Shape) -> [u32; 2] {
    let size = |level: u32| rounded(level_size(image, level, shape.scale), shape.alignment);
    if shape.tile == Tile::Line {
        let across = (0..image.levels).map(|level| size(level)[0]).sum();
        return [across, 1];
    }
    let first = size(0);
    if image.levels == 1 {
        return [level_size(image, 0, shape.scale)[0], first[1]];
    }
    let second = size(1);
    let (mut right, mut widest) = (0, 0);
    for level in 2..image.levels {
        let [across, down] = size(level);
        right += down;
        widest = widest.max(across);
    }
    [
        first[0].max(second[0] + widest),
        first[1] + second[1].max(right),
    ]
}

/// Where a level starts in its layer, in elements.
pub(super) fn level_place(
    image: &ImageDescription,
    generation: Generation,
    level: u32,
) -> [u32; 2] {
    let alignment = colour_alignment(image.format, Tile::Four, generation);
    let size = |level: u32| rounded(level_size(image, level, [1, 1]), alignment);
    match level {
        0 => [0, 0],
        1 => [0, size(0)[1]],
        _ => {
            let above: u32 = (2..level).map(|level| size(level)[1]).sum();
            [size(1)[0], size(0)[1] + above]
        }
    }
}

/// The plane, and its bytes.
fn plane(
    image: &ImageDescription,
    shape: &Shape,
    is_xe2: bool,
    starts_at: u64,
) -> Option<(Plane, u64)> {
    const MOST_ROW_BYTES: u32 = 1 << 18;
    let [across, down] = layer_size(image, shape);
    let across = across.checked_mul(shape.element_bytes)?;
    let is_deep = image.dimension == Dimension::Three;
    let (row_bytes, layer_rows, bytes) = match shape.tile {
        Tile::Rows | Tile::Line => {
            let row = across.next_multiple_of(row_alignment(image));
            let rows = u64::from(down) * u64::from(shape.slices);
            let layer = match shape.tile {
                Tile::Line => row / shape.element_bytes,
                _ => down,
            };
            (row, layer, u64::from(row) * rows)
        }
        Tile::Four | Tile::Stencil => {
            const TILE_ROWS: u32 = 32;
            let (tile, rows) = match shape.tile {
                Tile::Stencil => (across.div_ceil(64) * 128, 2 * TILE_ROWS),
                _ => (across.next_multiple_of(128), TILE_ROWS),
            };
            let layer = if is_deep {
                down.next_multiple_of(rows)
            } else {
                down
            };
            let all = u64::from(layer) * u64::from(shape.slices - 1) + u64::from(down);
            let tiles = all.div_ceil(rows.into());
            let tile_row = u64::from(tile) * u64::from(TILE_ROWS);
            (tile, layer, tiles * tile_row)
        }
        Tile::SixtyFour => {
            let samples = match shape.scale {
                [1, 1] => image.samples.max(1),
                _ => 1,
            };
            let [tile_bytes, tile_rows, together] =
                large_tile(shape.element_bytes, samples, is_xe2);
            let row = across.next_multiple_of(tile_bytes);
            let layer = down.next_multiple_of(tile_rows);
            let tiles = u64::from(row / tile_bytes) * u64::from(layer / tile_rows);
            let slices = u64::from(shape.slices.div_ceil(together));
            (row, layer, tiles * slices * LARGE_TILE_BYTES)
        }
    };
    let own = Plane {
        tile: shape.tile,
        alignment: shape.codes,
        row_bytes,
        layer_rows,
        starts_at,
    };
    (row_bytes <= MOST_ROW_BYTES).then_some((own, bytes))
}

const TILE_BYTES: u64 = 4 << 10;
const LARGE_TILE_BYTES: u64 = 64 << 10;

/// Screens read rows at larger steps than shaders.
const fn row_alignment(image: &ImageDescription) -> u32 {
    if image.uses.has(ImageUse::SHOWN) {
        256
    } else {
        64
    }
}

/// The name that others know our tiles by.
pub(super) const fn tile_modifier(generation: Generation) -> u64 {
    const INTEL: u64 = 1 << 56;
    match generation as u8 >= Generation::Gfx12Half as u8 {
        true => INTEL | 9,
        false => INTEL | 2,
    }
}

fn packed(plane: &Plane) -> u64 {
    let tile = TILES.iter().position(|own| *own == plane.tile);
    let [across, down] = plane.alignment;
    let kind = tile.unwrap_or(0) as u32 | across << 8 | down << 16;
    u64::from(plane.row_bytes) | u64::from(kind) << 32
}

fn unpacked(pitch: u64, rows: u64, starts_at: u64) -> Plane {
    let kind = (pitch >> 32) as u32;
    Plane {
        tile: TILES[(kind & 0xFF) as usize % TILES.len()],
        alignment: [kind >> 8 & 0xFF, kind >> 16 & 0xFF],
        row_bytes: pitch as u32,
        layer_rows: rows as u32,
        starts_at,
    }
}

/// The part of an image that shaders and targets see.
pub(super) fn plane_of(layout: &ImageLayout, is_stencil: bool) -> Plane {
    let numbers = &layout.own;
    match is_stencil {
        true => unpacked(
            numbers[own::STENCIL_PITCH],
            numbers[own::STENCIL_ROWS],
            numbers[own::STENCIL_AT],
        ),
        false => unpacked(numbers[own::PITCH], numbers[own::ROWS], 0),
    }
}

fn slices_of(image: &ImageDescription) -> u32 {
    match image.dimension {
        Dimension::Three => image.size[2],
        _ => image.layers.max(1),
    }
}

fn colour_shape(image: &ImageDescription, tile: Tile, generation: Generation) -> Shape {
    let format = image.format;
    let element_bytes = format.bytes();
    let samples = image.samples.max(1);
    let is_large = tile == Tile::SixtyFour;
    let alignment = match is_large {
        true => {
            let is_xe2 = generation >= Generation::Xe2;
            let [bytes, rows, _] = large_tile(element_bytes, samples, is_xe2);
            [bytes / element_bytes, rows]
        }
        false => colour_alignment(format, tile, generation),
    };
    let codes = match tile {
        Tile::SixtyFour => [3, 1],
        Tile::Line => [across_code(4, element_bytes, generation), 1],
        _ => [
            across_code(alignment[0], element_bytes, generation),
            down_code(alignment[1]),
        ],
    };
    Shape {
        element_bytes,
        tile,
        alignment,
        codes,
        scale: [1, 1],
        slices: slices_of(image) * samples,
    }
}

/// A depth or a stencil, of so many bytes.
fn depth_shape(
    image: &ImageDescription,
    element_bytes: u32,
    is_stencil: bool,
    generation: Generation,
) -> Shape {
    let samples = image.samples.max(1);
    let is_early = generation <= Generation::Gfx11;
    let is_large = samples > 1 && generation >= Generation::Gfx12Half;
    let tile = match (is_large, is_stencil && is_early) {
        (true, _) => Tile::SixtyFour,
        (false, true) => Tile::Stencil,
        (false, false) => Tile::Four,
    };
    let alignment = match (is_large, is_stencil) {
        (true, _) => {
            let [bytes, rows, _] = large_tile(element_bytes, 1, false);
            [bytes / element_bytes, rows]
        }
        (false, true) if is_early => [8, 8],
        (false, true) => [16, 8],
        (false, false) => depth_alignment(element_bytes, samples, generation),
    };
    let codes = match is_large {
        true => [3, 1],
        false => [
            across_code(alignment[0], element_bytes, generation),
            down_code(alignment[1]),
        ],
    };
    Shape {
        element_bytes,
        tile,
        alignment,
        codes,
        scale: sample_scale(samples),
        slices: slices_of(image),
    }
}

/// The tiles of an image of colours, or `None` where there can be none like it.
fn colour_tile(image: &ImageDescription, generation: Generation) -> Option<Tile> {
    let samples = image.samples.max(1);
    let is_half = generation >= Generation::Gfx12Half;
    let is_flat = image.dimension == Dimension::Two;
    let has_whole_size = image.format.bytes().is_power_of_two();
    let is_simple = is_flat && image.levels == 1 && samples == 1;
    let wants_rows = match image.tiling {
        Tiling::Rows | Tiling::Modifier(LINEAR_MODIFIER) => true,
        Tiling::Modifier(name) if name == tile_modifier(generation) && is_simple => false,
        Tiling::Modifier(_) => return None,
        Tiling::Best => !has_whole_size,
    };
    if wants_rows {
        let has_whole_layers = image.layers <= 1 || image.size[1].is_multiple_of(4);
        return (is_simple && has_whole_layers).then_some(Tile::Rows);
    }
    let is_sparse = image.uses.has(ImageUse::SPARSE);
    Some(match image.dimension {
        Dimension::One if samples > 1 => return None,
        Dimension::One => Tile::Line,
        Dimension::Two if is_half && (samples > 1 || is_sparse) => Tile::SixtyFour,
        _ => Tile::Four,
    })
}

/// How an image lies, or `None` where the GPU can't have it.
pub(super) fn layout_of(image: &ImageDescription, generation: Generation) -> Option<ImageLayout> {
    let format = image.format;
    let is_xe2 = generation >= Generation::Xe2;
    let mut numbers = [0; 6];
    let (main, bytes) = if format.is_depth_or_stencil() {
        let has_rows = !matches!(image.tiling, Tiling::Best);
        if has_rows || image.dimension != Dimension::Two {
            return None;
        }
        let depth = match format.has_depth() {
            true => {
                let element_bytes = if format == Format::D16Unorm { 2 } else { 4 };
                let shape = depth_shape(image, element_bytes, false, generation);
                Some(plane(image, &shape, is_xe2, 0)?)
            }
            false => None,
        };
        let stencil = match format.has_stencil() {
            true => {
                let starts_at = depth.map_or(0, |(_, bytes)| bytes);
                let starts_at = starts_at.next_multiple_of(LARGE_TILE_BYTES);
                let shape = depth_shape(image, 1, true, generation);
                Some(plane(image, &shape, is_xe2, starts_at)?)
            }
            false => None,
        };
        if let Some((own, _)) = &stencil {
            numbers[own::STENCIL_AT] = own.starts_at;
            numbers[own::STENCIL_PITCH] = packed(own);
            numbers[own::STENCIL_ROWS] = own.layer_rows.into();
        }
        let end = stencil.map(|(own, bytes)| own.starts_at + bytes);
        let (main, bytes) = depth.or(stencil)?;
        (main, end.unwrap_or(bytes))
    } else {
        let tile = colour_tile(image, generation)?;
        plane(image, &colour_shape(image, tile, generation), is_xe2, 0)?
    };
    numbers[own::PITCH] = packed(&main);
    numbers[own::ROWS] = main.layer_rows.into();
    let alignment = match main.tile {
        Tile::SixtyFour => LARGE_TILE_BYTES,
        _ => TILE_BYTES,
    };
    let is_simple = image.levels == 1 && image.layers <= 1 && image.samples <= 1;
    let modifier = match main.tile {
        Tile::Rows => LINEAR_MODIFIER,
        Tile::Four if is_simple && image.dimension == Dimension::Two => tile_modifier(generation),
        _ => NO_MODIFIER,
    };
    let layer_bytes = match main.tile {
        Tile::Line => u64::from(main.row_bytes),
        Tile::Rows => u64::from(main.row_bytes) * u64::from(main.layer_rows),
        _ => bytes / u64::from(slices_of(image)),
    };
    let mut levels = [LevelPlace::default(); MOST_LEVELS];
    levels[0] = LevelPlace {
        offset: 0,
        row_bytes: main.row_bytes,
        slice_bytes: layer_bytes,
    };
    Some(ImageLayout {
        bytes: bytes.next_multiple_of(alignment),
        alignment,
        layer_bytes,
        levels,
        modifier,
        own: numbers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(format: Format, size: [u32; 3], levels: u32, samples: u32) -> ImageDescription {
        ImageDescription {
            dimension: Dimension::Two,
            format,
            size,
            levels,
            layers: 1,
            samples,
            uses: ImageUse::SAMPLED,
            tiling: Tiling::Best,
        }
    }

    #[test]
    fn a_picture_of_a_screen_fills_whole_tiles() {
        let own = image(Format::Bgra8Unorm, [1920, 1080, 1], 1, 1);
        let layout = layout_of(&own, Generation::Gfx12).unwrap();
        let plane = plane_of(&layout, false);
        assert_eq!((plane.tile, plane.row_bytes), (Tile::Four, 7680));
        assert_eq!(layout.bytes, 7680 * 1088);
        assert_eq!(layout.modifier, 1 << 56 | 2);
        assert_eq!(plane.alignment, [3, 1]);
        let late = plane_of(&layout_of(&own, Generation::Xe2).unwrap(), false);
        assert_eq!(late.alignment, [1, 1]);
    }

    #[test]
    fn small_levels_are_beside_the_second() {
        let own = image(Format::Rgba8Unorm, [256, 256, 1], 9, 1);
        let generation = Generation::Gfx9;
        assert_eq!(level_place(&own, generation, 1), [0, 256]);
        assert_eq!(level_place(&own, generation, 2), [128, 256]);
        assert_eq!(level_place(&own, generation, 3), [128, 320]);
        let layout = layout_of(&own, generation).unwrap();
        let plane = plane_of(&layout, false);
        assert_eq!((plane.row_bytes, plane.layer_rows), (1024, 256 + 132));
        assert_eq!(layout.bytes, 1024 * 416);
    }

    #[test]
    fn a_stencil_comes_after_its_depth() {
        for generation in [Generation::Gfx9, Generation::Gfx12, Generation::Xe3] {
            let own = image(Format::D32FloatS8Uint, [640, 480, 1], 1, 1);
            let layout = layout_of(&own, generation).unwrap();
            let [depth, stencil] = [false, true].map(|own| plane_of(&layout, own));
            assert_eq!(depth.row_bytes, 2560);
            assert!(stencil.starts_at >= 2560 * 480, "{generation:?}");
            assert!(stencil.starts_at.is_multiple_of(4096));
            let is_early = generation == Generation::Gfx9;
            assert_eq!(stencil.tile == Tile::Stencil, is_early);
            assert_eq!(stencil.row_bytes, if is_early { 1280 } else { 640 });
            assert!(layout.bytes >= stencil.starts_at + 640 * 480);
        }
    }

    #[test]
    fn samples_are_layers_or_lie_side_by_side() {
        let own = image(Format::Rgba8Unorm, [100, 100, 1], 1, 4);
        let layout = layout_of(&own, Generation::Gfx11).unwrap();
        let plane = plane_of(&layout, false);
        assert_eq!((plane.row_bytes, plane.layer_rows), (512, 100));
        assert_eq!(layout.bytes, 512 * 416);
        let large = layout_of(&own, Generation::Gfx12Half).unwrap();
        assert_eq!(plane_of(&large, false).tile, Tile::SixtyFour);
        assert_eq!(large.bytes, 4 * LARGE_TILE_BYTES);
        let depth = image(Format::D32Float, [100, 100, 1], 1, 4);
        let layout = layout_of(&depth, Generation::Gfx9).unwrap();
        assert_eq!(plane_of(&layout, false).row_bytes, 896);
    }

    #[test]
    fn rows_are_only_for_simple_images() {
        let mut own = image(Format::Rgb32Float, [10, 10, 1], 1, 1);
        let layout = layout_of(&own, Generation::Gfx9).unwrap();
        assert_eq!(layout.levels[0].row_bytes, 128);
        assert_eq!(layout.modifier, LINEAR_MODIFIER);
        own.levels = 2;
        assert_eq!(layout_of(&own, Generation::Gfx9), None);
    }
}
