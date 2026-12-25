//! Images, the parts of them that shaders and targets see, and how they are sampled.

use crate::bits::bits;
use crate::format::Format;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dimension {
    One,
    Two,
    Three,
}

bits! {
    /// What an image is used for.
    ImageUse: u16 {
        COPY_FROM = 0;
        COPY_TO = 1;
        SAMPLED = 2;
        /// Shaders write it.
        STORAGE = 3;
        COLOUR_TARGET = 4;
        DEPTH_TARGET = 5;
        /// A screen or another program's window shows it.
        SHOWN = 6;
        VIDEO = 7;
        /// It is also seen through formats of other numbers.
        OTHER_FORMATS = 8;
        /// Its layers are also the sides of cubes.
        CUBES = 9;
        /// The layers of its depth are also seen as an array.
        SLICES = 10;
        /// Two images of the same description lie the same way in shared memory.
        ALIASED = 11;
        /// Memory comes later, piece by piece.
        SPARSE = 12;
    }
}

/// How an image's texels lie in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Tiling {
    /// As the GPU is fastest.
    #[default]
    Best,
    /// Row after row, for programs that write the texels themselves.
    Rows,
    /// As a DRM format modifier says, to share with others.
    Modifier(u64),
}

/// An image before it has memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageDescription {
    pub dimension: Dimension,
    pub format: Format,
    /// Across, down and deep, in texels.
    pub size: [u32; 3],
    pub levels: u32,
    pub layers: u32,
    pub samples: u32,
    pub uses: ImageUse,
    pub tiling: Tiling,
}

impl ImageDescription {
    /// The size of a level in texels, never less than one.
    pub const fn level_size(&self, level: u32) -> [u32; 3] {
        const fn at(size: u32, level: u32) -> u32 {
            let own = size >> level;
            if own == 0 { 1 } else { own }
        }
        [
            at(self.size[0], level),
            at(self.size[1], level),
            match self.dimension {
                Dimension::Three => at(self.size[2], level),
                _ => 1,
            },
        ]
    }

    /// The size of a level in blocks of texels.
    pub const fn level_blocks(&self, level: u32) -> [u32; 3] {
        let [across, down, deep] = self.level_size(level);
        let [blocks_across, blocks_down] = self.format.blocks([across, down]);
        [blocks_across, blocks_down, deep]
    }

    /// The most levels an image of this size can have.
    pub fn most_levels(&self) -> u32 {
        let [across, down, deep] = self.size;
        let deep = if self.dimension == Dimension::Three {
            deep
        } else {
            1
        };
        across.max(down).max(deep).max(1).ilog2() + 1
    }
}

/// Where a level is in an image's memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LevelPlace {
    pub offset: u64,
    /// The bytes from a row of blocks to the next, and from a slice of the depth to the next.
    pub row_bytes: u32,
    pub slice_bytes: u64,
}

/// The most levels any image has.
pub const MOST_LEVELS: usize = 16;

/// How an image lies in memory. Its layers are `layer_bytes` apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageLayout {
    pub bytes: u64,
    pub alignment: u64,
    pub layer_bytes: u64,
    pub levels: [LevelPlace; MOST_LEVELS],
    /// The DRM format modifier that names it, where one does.
    pub modifier: u64,
    /// The driver's own: how the tiles are, and where what goes with them is.
    pub own: [u64; 6],
}

impl ImageLayout {
    /// Rows after each other, each a multiple of `row_alignment` bytes.
    pub fn rows(image: &ImageDescription, row_alignment: u32, alignment: u64) -> Self {
        let mut levels = [LevelPlace::default(); MOST_LEVELS];
        let mut end = 0u64;
        let block_bytes = image.format.bytes() * image.samples.max(1);
        for (level, place) in (0..image.levels).zip(&mut levels) {
            let [across, down, deep] = image.level_blocks(level);
            let row_bytes = (across * block_bytes).next_multiple_of(row_alignment);
            let slice_bytes = u64::from(row_bytes) * u64::from(down);
            end = end.next_multiple_of(alignment);
            *place = LevelPlace {
                offset: end,
                row_bytes,
                slice_bytes,
            };
            end += slice_bytes * u64::from(deep);
        }
        let layer_bytes = end.next_multiple_of(alignment);
        Self {
            bytes: layer_bytes * u64::from(image.layers.max(1)),
            alignment,
            layer_bytes,
            levels,
            modifier: LINEAR_MODIFIER,
            own: [0; 6],
        }
    }

    /// Where a block of texels is, for an image in rows.
    pub const fn block_offset(&self, level: u32, layer: u32, block: [u32; 3], bytes: u32) -> u64 {
        let place = &self.levels[level as usize];
        self.layer_bytes * layer as u64
            + place.offset
            + place.slice_bytes * block[2] as u64
            + place.row_bytes as u64 * block[1] as u64
            + block[0] as u64 * bytes as u64
    }
}

/// `DRM_FORMAT_MOD_LINEAR` and `DRM_FORMAT_MOD_INVALID`.
pub const LINEAR_MODIFIER: u64 = 0;
pub const NO_MODIFIER: u64 = 0x00FF_FFFF_FFFF_FFFF;

/// An image in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Image {
    /// Where it is for the GPU.
    pub address: u64,
    pub description: ImageDescription,
    pub layout: ImageLayout,
}

/// Which part of a texel is meant, for formats with a depth and a stencil.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Aspect {
    #[default]
    Colour,
    Depth,
    Stencil,
}

/// Where a channel that a shader sees comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    Red,
    Green,
    Blue,
    Alpha,
    Zero,
    One,
}

/// Every channel from its own.
pub const AS_IT_IS: [Source; 4] = [Source::Red, Source::Green, Source::Blue, Source::Alpha];

/// The shape a shader sees an image in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewShape {
    One,
    Two,
    Three,
    Cube,
}

/// A part of an image as a shader or a target sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageView {
    pub image: Image,
    pub format: Format,
    pub aspect: Aspect,
    pub shape: ViewShape,
    pub is_arrayed: bool,
    pub first_level: u32,
    pub levels: u32,
    /// Layers, or slices of the depth where those are seen as layers.
    pub first_layer: u32,
    pub layers: u32,
    pub sources: [Source; 4],
    /// The finest level a sampler may take, however its own limits are.
    pub least_level: Float,
}

/// A float that can be compared and hashed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]

pub struct Float(pub u32);

impl Float {
    pub const fn of(value: f32) -> Self {
        Self(value.to_bits())
    }

    pub const fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}

impl ImageView {
    /// All of `image`, as it was described.
    pub fn whole(image: Image) -> Self {
        let description = &image.description;
        let aspect = if description.format.has_depth() {
            Aspect::Depth
        } else if description.format.has_stencil() {
            Aspect::Stencil
        } else {
            Aspect::Colour
        };
        Self {
            image,
            format: description.format,
            aspect,
            shape: match description.dimension {
                Dimension::One => ViewShape::One,
                Dimension::Two => ViewShape::Two,
                Dimension::Three => ViewShape::Three,
            },
            is_arrayed: description.layers > 1,
            first_level: 0,
            levels: description.levels,
            first_layer: 0,
            layers: description.layers,
            sources: AS_IT_IS,
            least_level: Float::default(),
        }
    }

    /// One level and layer of it.
    #[must_use]
    pub fn part(mut self, level: u32, layer: u32) -> Self {
        self.first_level += level;
        self.levels = 1;
        self.first_layer += layer;
        self.layers = 1;
        self
    }

    /// The size of its first level in texels of its own format, which may see each block of
    /// another as one texel.
    pub const fn size(&self) -> [u32; 3] {
        let description = &self.image.description;
        if description.format.is_compressed() && !self.format.is_compressed() {
            description.level_blocks(self.first_level)
        } else {
            description.level_size(self.first_level)
        }
    }
}

/// Texels in memory that a shader reads as an image of one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BufferView {
    pub address: u64,
    pub format: Format,
    pub texels: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Filter {
    #[default]
    Nearest,
    Linear,
}

/// What is beyond an image's sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Beyond {
    #[default]
    Repeat,
    RepeatMirrored,
    /// The texels at the side go on.
    Side,
    /// Mirrored once, then the side goes on.
    MirroredOnce,
    Border,
    /// The older rule of OpenGL: halfway to the border.
    SideAndBorder,
}

/// How many samples decide, for each of a depth, a stencil or a texel that is compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Compare {
    Never,
    Less,
    Equal,
    LessOrEqual,
    Greater,
    NotEqual,
    GreaterOrEqual,
    #[default]
    Always,
}

impl Compare {
    /// Whether `new` passes against `old`.
    pub fn passes<T: PartialOrd>(self, new: T, old: T) -> bool {
        match self {
            Compare::Never => false,
            Compare::Less => new < old,
            Compare::Equal => new == old,
            Compare::LessOrEqual => new <= old,
            Compare::Greater => new > old,
            Compare::NotEqual => new != old,
            Compare::GreaterOrEqual => new >= old,
            Compare::Always => true,
        }
    }
}

/// What a linear filter makes of its texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Reduction {
    #[default]
    Average,
    Least,
    Most,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorderColour {
    /// Zeros, with the alpha zero or one.
    Transparent,
    Black,
    White,
    /// Red, green, blue and alpha as a shader sees them.
    Own([u32; 4]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sampler {
    /// When the image is shown larger, and smaller.
    pub larger: Filter,
    pub smaller: Filter,
    pub between_levels: Filter,
    /// Only the first level is used.
    pub has_no_levels: bool,
    pub beyond: [Beyond; 3],
    pub level_bias: Float,
    pub least_level: Float,
    pub most_level: Float,
    /// The most samples along the longer side of a pixel's area.
    pub anisotropy: u32,
    pub compare: Option<Compare>,
    pub reduction: Reduction,
    pub border: BorderColour,
    /// Places are in texels, not from zero to one.
    pub counts_texels: bool,
    /// The sides of a cube meet without a seam.
    pub is_seamless: bool,
}

impl Default for Sampler {
    fn default() -> Self {
        Self {
            larger: Filter::Nearest,
            smaller: Filter::Nearest,
            between_levels: Filter::Nearest,
            has_no_levels: false,
            beyond: [Beyond::Side; 3],
            level_bias: Float::default(),
            least_level: Float::default(),
            most_level: Float::of(1000.0),
            anisotropy: 1,
            compare: None,
            reduction: Reduction::Average,
            border: BorderColour::Transparent,
            counts_texels: false,
            is_seamless: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_in_rows_follow_each_other() {
        let image = ImageDescription {
            dimension: Dimension::Two,
            format: Format::Bc1RgbUnorm,
            size: [13, 9, 1],
            levels: 4,
            layers: 2,
            samples: 1,
            uses: ImageUse::SAMPLED,
            tiling: Tiling::Rows,
        };
        assert_eq!(image.most_levels(), 4);
        let layout = ImageLayout::rows(&image, 16, 64);
        assert_eq!(layout.levels[0].row_bytes, 32);
        assert_eq!(layout.levels[1].offset, 128);
        assert_eq!(layout.levels[2].offset, 192);
        assert_eq!(layout.levels[3].offset, 256);
        assert_eq!(layout.layer_bytes, 320);
        assert_eq!(layout.bytes, 640);
        assert_eq!(layout.block_offset(0, 1, [2, 1, 0], 8), 320 + 32 + 16);
    }
}
