//! The formats of images: which bits of a texel, or of a block of texels, mean what.

/// What the bits of a number mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Numbers {
    /// From zero to one.
    Unorm,
    /// From minus one to one.
    Snorm,
    Uint,
    Sint,
    Float,
    /// From zero to one along the curve of sRGB; an alpha is even.
    Srgb,
}

/// The place of a number in a texel: its first bit and how many it has, none where it is
/// missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Field {
    pub first: u8,
    pub bits: u8,
}

/// How several texels are packed into one block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockCoding {
    /// BC1; whether its fourth colour can be transparent.
    Bc1 {
        has_alpha: bool,
    },
    Bc2,
    Bc3,
    Bc4 {
        is_signed: bool,
    },
    Bc5 {
        is_signed: bool,
    },
    Bc6 {
        is_signed: bool,
    },
    Bc7,
    Etc2,
    /// ETC2 with texels that are wholly transparent.
    Etc2Punched,
    Etc2Alpha,
    EacRed {
        is_signed: bool,
    },
    EacRedGreen {
        is_signed: bool,
    },
    /// ASTC; whether its colours may be brighter than one.
    Astc {
        is_high: bool,
    },
}

/// How a format's bytes hold its texels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Coding {
    /// Red, green, blue and alpha, each on its own.
    Plain {
        fields: [Field; 4],
    },
    /// Three numbers of nine bits with one exponent of five.
    SharedExponent,
    /// A depth, a stencil or both.
    DepthStencil {
        depth: Option<Field>,
        stencil: Option<Field>,
    },
    Blocks(BlockCoding),
}

/// All there is to know about a format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Layout {
    /// How many texels a block has across and down: one of each where texels stand alone.
    pub block: [u32; 2],
    /// The bytes of a block.
    pub bytes: u32,
    pub numbers: Numbers,
    pub coding: Coding,
}

const NONE: Field = Field { first: 0, bits: 0 };

const fn field(first: u8, bits: u8) -> Field {
    Field { first, bits }
}

const fn plain(bytes: u32, fields: [Field; 4], numbers: Numbers) -> Layout {
    Layout {
        block: [1, 1],
        bytes,
        numbers,
        coding: Coding::Plain { fields },
    }
}

/// `count` numbers of `bits` bits one after another.
const fn even(bits: u8, count: u8, numbers: Numbers) -> Layout {
    let mut fields = [NONE; 4];
    let mut place = 0;
    while place < count {
        fields[place as usize] = field(place * bits, bits);
        place += 1;
    }
    plain(bits as u32 * count as u32 / 8, fields, numbers)
}

/// Numbers of `sizes` bits from the lowest on, the first of them red, or blue where
/// `is_reversed`.
const fn packed(bytes: u32, sizes: [u8; 4], is_reversed: bool, numbers: Numbers) -> Layout {
    let mut fields = [NONE; 4];
    let mut first = 0;
    let mut place = 0;
    while place < 4 {
        let channel = if is_reversed && place < 3 {
            2 - place
        } else {
            place
        };
        fields[channel] = field(first, sizes[place]);
        first += sizes[place];
        place += 1;
    }
    plain(bytes, fields, numbers)
}

/// The same with the alpha in the lowest bits.
const fn alpha_first(sizes: [u8; 4], numbers: Numbers) -> Layout {
    let [alpha, blue, green, red] = sizes;
    let fields = [
        field(alpha + blue + green, red),
        field(alpha + blue, green),
        field(alpha, blue),
        field(0, alpha),
    ];
    plain(2, fields, numbers)
}

const fn depth(bytes: u32, depth: u8, stencil: Option<Field>, numbers: Numbers) -> Layout {
    let depth = match depth {
        0 => None,
        bits => Some(field(0, bits)),
    };
    Layout {
        block: [1, 1],
        bytes,
        numbers,
        coding: Coding::DepthStencil { depth, stencil },
    }
}

const fn blocks(bytes: u32, coding: BlockCoding, numbers: Numbers) -> Layout {
    Layout {
        block: [4, 4],
        bytes,
        numbers,
        coding: Coding::Blocks(coding),
    }
}

const fn astc(width: u32, height: u32, numbers: Numbers) -> Layout {
    Layout {
        block: [width, height],
        bytes: 16,
        numbers,
        coding: Coding::Blocks(BlockCoding::Astc {
            is_high: matches!(numbers, Numbers::Float),
        }),
    }
}

macro_rules! formats {
    ($($name:ident = $layout:expr;)*) => {
        /// A format of an image's texels.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[repr(u8)]
        pub enum Format {
            $($name,)*
        }

        impl Format {
            /// Every format.
            pub const ALL: &'static [Format] = &[$(Format::$name,)*];
        }

        const LAYOUTS: &[Layout] = &[$($layout,)*];
    };
}

use BlockCoding as B;
use Numbers::{Float, Sint, Snorm, Srgb, Uint, Unorm};

formats! {
    R8Unorm = even(8, 1, Unorm);
    R8Snorm = even(8, 1, Snorm);
    R8Uint = even(8, 1, Uint);
    R8Sint = even(8, 1, Sint);
    R8Srgb = even(8, 1, Srgb);
    Rg8Unorm = even(8, 2, Unorm);
    Rg8Snorm = even(8, 2, Snorm);
    Rg8Uint = even(8, 2, Uint);
    Rg8Sint = even(8, 2, Sint);
    Rg8Srgb = even(8, 2, Srgb);
    Rgba8Unorm = even(8, 4, Unorm);
    Rgba8Snorm = even(8, 4, Snorm);
    Rgba8Uint = even(8, 4, Uint);
    Rgba8Sint = even(8, 4, Sint);
    Rgba8Srgb = even(8, 4, Srgb);
    Bgra8Unorm = packed(4, [8; 4], true, Unorm);
    Bgra8Srgb = packed(4, [8; 4], true, Srgb);
    R16Unorm = even(16, 1, Unorm);
    R16Snorm = even(16, 1, Snorm);
    R16Uint = even(16, 1, Uint);
    R16Sint = even(16, 1, Sint);
    R16Float = even(16, 1, Float);
    Rg16Unorm = even(16, 2, Unorm);
    Rg16Snorm = even(16, 2, Snorm);
    Rg16Uint = even(16, 2, Uint);
    Rg16Sint = even(16, 2, Sint);
    Rg16Float = even(16, 2, Float);
    Rgba16Unorm = even(16, 4, Unorm);
    Rgba16Snorm = even(16, 4, Snorm);
    Rgba16Uint = even(16, 4, Uint);
    Rgba16Sint = even(16, 4, Sint);
    Rgba16Float = even(16, 4, Float);
    R32Uint = even(32, 1, Uint);
    R32Sint = even(32, 1, Sint);
    R32Float = even(32, 1, Float);
    Rg32Uint = even(32, 2, Uint);
    Rg32Sint = even(32, 2, Sint);
    Rg32Float = even(32, 2, Float);
    Rgb32Uint = even(32, 3, Uint);
    Rgb32Sint = even(32, 3, Sint);
    Rgb32Float = even(32, 3, Float);
    Rgba32Uint = even(32, 4, Uint);
    Rgba32Sint = even(32, 4, Sint);
    Rgba32Float = even(32, 4, Float);
    R64Uint = even(64, 1, Uint);
    R64Sint = even(64, 1, Sint);
    Rgb10A2Unorm = packed(4, [10, 10, 10, 2], false, Unorm);
    Rgb10A2Uint = packed(4, [10, 10, 10, 2], false, Uint);
    Bgr10A2Unorm = packed(4, [10, 10, 10, 2], true, Unorm);
    Bgr10A2Uint = packed(4, [10, 10, 10, 2], true, Uint);
    Rg11B10Float = packed(4, [11, 11, 10, 0], false, Float);
    Rgb9E5Float = Layout {
        block: [1, 1],
        bytes: 4,
        numbers: Float,
        coding: Coding::SharedExponent,
    };
    Rgb565Unorm = packed(2, [5, 6, 5, 0], false, Unorm);
    Bgr565Unorm = packed(2, [5, 6, 5, 0], true, Unorm);
    Rgb5A1Unorm = packed(2, [5, 5, 5, 1], false, Unorm);
    Bgr5A1Unorm = packed(2, [5, 5, 5, 1], true, Unorm);
    A1Bgr5Unorm = alpha_first([1, 5, 5, 5], Unorm);
    Rgba4Unorm = packed(2, [4; 4], false, Unorm);
    Bgra4Unorm = packed(2, [4; 4], true, Unorm);
    A4Bgr4Unorm = alpha_first([4; 4], Unorm);
    D16Unorm = depth(2, 16, None, Unorm);
    X8D24Unorm = depth(4, 24, None, Unorm);
    D24UnormS8Uint = depth(4, 24, Some(field(24, 8)), Unorm);
    D32Float = depth(4, 32, None, Float);
    D32FloatS8Uint = depth(8, 32, Some(field(32, 8)), Float);
    S8Uint = depth(1, 0, Some(field(0, 8)), Uint);
    Bc1RgbUnorm = blocks(8, B::Bc1 { has_alpha: false }, Unorm);
    Bc1RgbSrgb = blocks(8, B::Bc1 { has_alpha: false }, Srgb);
    Bc1RgbaUnorm = blocks(8, B::Bc1 { has_alpha: true }, Unorm);
    Bc1RgbaSrgb = blocks(8, B::Bc1 { has_alpha: true }, Srgb);
    Bc2Unorm = blocks(16, B::Bc2, Unorm);
    Bc2Srgb = blocks(16, B::Bc2, Srgb);
    Bc3Unorm = blocks(16, B::Bc3, Unorm);
    Bc3Srgb = blocks(16, B::Bc3, Srgb);
    Bc4Unorm = blocks(8, B::Bc4 { is_signed: false }, Unorm);
    Bc4Snorm = blocks(8, B::Bc4 { is_signed: true }, Snorm);
    Bc5Unorm = blocks(16, B::Bc5 { is_signed: false }, Unorm);
    Bc5Snorm = blocks(16, B::Bc5 { is_signed: true }, Snorm);
    Bc6Ufloat = blocks(16, B::Bc6 { is_signed: false }, Float);
    Bc6Sfloat = blocks(16, B::Bc6 { is_signed: true }, Float);
    Bc7Unorm = blocks(16, B::Bc7, Unorm);
    Bc7Srgb = blocks(16, B::Bc7, Srgb);
    Etc2RgbUnorm = blocks(8, B::Etc2, Unorm);
    Etc2RgbSrgb = blocks(8, B::Etc2, Srgb);
    Etc2RgbA1Unorm = blocks(8, B::Etc2Punched, Unorm);
    Etc2RgbA1Srgb = blocks(8, B::Etc2Punched, Srgb);
    Etc2RgbaUnorm = blocks(16, B::Etc2Alpha, Unorm);
    Etc2RgbaSrgb = blocks(16, B::Etc2Alpha, Srgb);
    EacR11Unorm = blocks(8, B::EacRed { is_signed: false }, Unorm);
    EacR11Snorm = blocks(8, B::EacRed { is_signed: true }, Snorm);
    EacRg11Unorm = blocks(16, B::EacRedGreen { is_signed: false }, Unorm);
    EacRg11Snorm = blocks(16, B::EacRedGreen { is_signed: true }, Snorm);
    Astc4x4Unorm = astc(4, 4, Unorm);
    Astc4x4Srgb = astc(4, 4, Srgb);
    Astc4x4Float = astc(4, 4, Float);
    Astc5x4Unorm = astc(5, 4, Unorm);
    Astc5x4Srgb = astc(5, 4, Srgb);
    Astc5x4Float = astc(5, 4, Float);
    Astc5x5Unorm = astc(5, 5, Unorm);
    Astc5x5Srgb = astc(5, 5, Srgb);
    Astc5x5Float = astc(5, 5, Float);
    Astc6x5Unorm = astc(6, 5, Unorm);
    Astc6x5Srgb = astc(6, 5, Srgb);
    Astc6x5Float = astc(6, 5, Float);
    Astc6x6Unorm = astc(6, 6, Unorm);
    Astc6x6Srgb = astc(6, 6, Srgb);
    Astc6x6Float = astc(6, 6, Float);
    Astc8x5Unorm = astc(8, 5, Unorm);
    Astc8x5Srgb = astc(8, 5, Srgb);
    Astc8x5Float = astc(8, 5, Float);
    Astc8x6Unorm = astc(8, 6, Unorm);
    Astc8x6Srgb = astc(8, 6, Srgb);
    Astc8x6Float = astc(8, 6, Float);
    Astc8x8Unorm = astc(8, 8, Unorm);
    Astc8x8Srgb = astc(8, 8, Srgb);
    Astc8x8Float = astc(8, 8, Float);
    Astc10x5Unorm = astc(10, 5, Unorm);
    Astc10x5Srgb = astc(10, 5, Srgb);
    Astc10x5Float = astc(10, 5, Float);
    Astc10x6Unorm = astc(10, 6, Unorm);
    Astc10x6Srgb = astc(10, 6, Srgb);
    Astc10x6Float = astc(10, 6, Float);
    Astc10x8Unorm = astc(10, 8, Unorm);
    Astc10x8Srgb = astc(10, 8, Srgb);
    Astc10x8Float = astc(10, 8, Float);
    Astc10x10Unorm = astc(10, 10, Unorm);
    Astc10x10Srgb = astc(10, 10, Srgb);
    Astc10x10Float = astc(10, 10, Float);
    Astc12x10Unorm = astc(12, 10, Unorm);
    Astc12x10Srgb = astc(12, 10, Srgb);
    Astc12x10Float = astc(12, 10, Float);
    Astc12x12Unorm = astc(12, 12, Unorm);
    Astc12x12Srgb = astc(12, 12, Srgb);
    Astc12x12Float = astc(12, 12, Float);
}

impl Format {
    pub const fn layout(self) -> Layout {
        LAYOUTS[self as usize]
    }

    /// The bytes of a texel, or of a block of them.
    pub const fn bytes(self) -> u32 {
        self.layout().bytes
    }

    pub const fn is_compressed(self) -> bool {
        matches!(self.layout().coding, Coding::Blocks(_))
    }

    pub const fn has_depth(self) -> bool {
        matches!(
            self.layout().coding,
            Coding::DepthStencil { depth: Some(_), .. }
        )
    }

    pub const fn has_stencil(self) -> bool {
        matches!(
            self.layout().coding,
            Coding::DepthStencil {
                stencil: Some(_),
                ..
            }
        )
    }

    pub const fn is_depth_or_stencil(self) -> bool {
        self.has_depth() || self.has_stencil()
    }

    /// Whether a shader reads whole numbers from it.
    pub const fn is_whole(self) -> bool {
        matches!(self.layout().numbers, Uint | Sint)
    }

    pub const fn is_srgb(self) -> bool {
        matches!(self.layout().numbers, Srgb)
    }

    /// How many blocks cover `size` texels across and down.
    pub const fn blocks(self, size: [u32; 2]) -> [u32; 2] {
        let block = self.layout().block;
        [size[0].div_ceil(block[0]), size[1].div_ceil(block[1])]
    }

    /// Which of red, green, blue and alpha it has.
    pub const fn channels(self) -> [bool; 4] {
        match self.layout().coding {
            Coding::Plain { fields } => [
                fields[0].bits != 0,
                fields[1].bits != 0,
                fields[2].bits != 0,
                fields[3].bits != 0,
            ],
            Coding::SharedExponent => [true, true, true, false],
            Coding::DepthStencil { .. } => [true, false, false, false],
            Coding::Blocks(coding) => match coding {
                B::Bc4 { .. } | B::EacRed { .. } => [true, false, false, false],
                B::Bc5 { .. } | B::EacRedGreen { .. } => [true, true, false, false],
                B::Bc1 { has_alpha: false } | B::Bc6 { .. } | B::Etc2 => [true, true, true, false],
                _ => [true; 4],
            },
        }
    }

    /// The format with the same bits whose colours are along sRGB's curve, or aren't.
    pub fn with_srgb(self, is_srgb: bool) -> Option<Self> {
        let own = self.layout();
        let numbers = if is_srgb { Srgb } else { Unorm };
        if own.numbers == numbers {
            return Some(self);
        }
        let wanted = Layout { numbers, ..own };
        match own.numbers {
            Srgb | Unorm => Self::ALL
                .iter()
                .copied()
                .find(|other| other.layout() == wanted),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fields_of_a_texel_fill_its_bytes_without_overlap() {
        for &format in Format::ALL {
            let layout = format.layout();
            let Coding::Plain { fields } = layout.coding else {
                continue;
            };
            let mut taken = 0u128;
            for own in fields {
                let bits = ((1u128 << own.bits) - 1) << own.first;
                assert_eq!(taken & bits, 0, "{format:?}");
                taken |= bits;
            }
            assert_eq!(
                taken,
                (1u128 << (layout.bytes * 8 - 1) << 1).wrapping_sub(1)
            );
        }
    }

    #[test]
    fn sizes_that_programs_rely_on() {
        assert_eq!(Format::Rgba8Unorm.bytes(), 4);
        assert_eq!(Format::D32FloatS8Uint.bytes(), 8);
        assert_eq!(Format::Bc1RgbUnorm.blocks([5, 4]), [2, 1]);
        assert_eq!(Format::Astc10x6Srgb.blocks([20, 7]), [2, 2]);
        assert_eq!(Format::Bgra8Unorm.with_srgb(true), Some(Format::Bgra8Srgb));
        assert_eq!(Format::R32Float.with_srgb(true), None);
    }
}
