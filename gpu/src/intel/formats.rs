//! What the formats are called by Intel's GPUs, and since when each can be used for what.

use crate::format::{BlockCoding, Coding, Format, Numbers};
use crate::image::Source;
use eggos_shader_compiler::attributes::{AttributeFormat, AttributeKind, AttributeLayout};
use eggos_shader_compiler::intel::{Generation, SurfaceTexel, surface_texel};
use eggos_shader_compiler::ir::{TexelFormat, TexelKind};

/// Where the channels of a format are among those of the hardware's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    AsItIs,
    /// Red and blue the other way round.
    Turned,
    /// One channel that the hardware calls grey, and a second that it calls alpha.
    Grey,
    GreyAndAlpha,
}

impl Order {
    /// Where the hardware has a channel of the format's.
    pub(super) const fn place(self, source: Source) -> Source {
        match (self, source) {
            (Self::Turned, Source::Red) => Source::Blue,
            (Self::Turned, Source::Blue) => Source::Red,
            (Self::Grey | Self::GreyAndAlpha, Source::Blue) => Source::Zero,
            (Self::Grey, Source::Green) => Source::Zero,
            (Self::GreyAndAlpha, Source::Green) => Source::Alpha,
            (Self::Grey | Self::GreyAndAlpha, Source::Alpha) => Source::One,
            (_, source) => source,
        }
    }
}

/// A format of the hardware's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SurfaceFormat {
    pub code: u32,
    pub order: Order,
    /// Whether it can be filtered, drawn to, blended, and written by shaders.
    pub is_filtered: bool,
    pub is_target: bool,
    pub is_blended: bool,
    pub is_written: bool,
}

const fn known(code: u32) -> SurfaceFormat {
    SurfaceFormat {
        code,
        order: Order::AsItIs,
        is_filtered: true,
        is_target: true,
        is_blended: true,
        is_written: true,
    }
}

const fn whole(code: u32) -> SurfaceFormat {
    SurfaceFormat {
        is_filtered: false,
        is_blended: false,
        ..known(code)
    }
}

const fn sampled(code: u32) -> SurfaceFormat {
    SurfaceFormat {
        is_target: false,
        is_blended: false,
        is_written: false,
        ..known(code)
    }
}

const fn drawn(code: u32, order: Order) -> SurfaceFormat {
    SurfaceFormat {
        order,
        is_written: false,
        ..known(code)
    }
}

/// The place of an ASTC block's size in the list of them.
const fn astc_place([across, down]: [u32; 2]) -> u32 {
    const fn side(texels: u32) -> u32 {
        match texels {
            4 => 0,
            5 => 1,
            6 => 2,
            8 => 4,
            10 => 6,
            _ => 7,
        }
    }
    side(across) << 3 | side(down)
}

fn block_format(format: Format, coding: BlockCoding, generation: Generation) -> Option<u32> {
    let layout = format.layout();
    let is_srgb = layout.numbers == Numbers::Srgb;
    let either = |even: u32, curved: u32| if is_srgb { curved } else { even };
    Some(match coding {
        BlockCoding::Bc1 { has_alpha: true } => either(390, 395),
        BlockCoding::Bc1 { has_alpha: false } => either(401, 384),
        BlockCoding::Bc2 => either(391, 396),
        BlockCoding::Bc3 => either(392, 397),
        BlockCoding::Bc4 { is_signed: false } => 393,
        BlockCoding::Bc4 { is_signed: true } => 409,
        BlockCoding::Bc5 { is_signed: false } => 394,
        BlockCoding::Bc5 { is_signed: true } => 410,
        BlockCoding::Bc6 { is_signed: true } => 417,
        BlockCoding::Bc6 { is_signed: false } => 420,
        BlockCoding::Bc7 => either(418, 419),
        BlockCoding::Etc2 => either(426, 431),
        BlockCoding::Etc2Punched => either(448, 449),
        BlockCoding::Etc2Alpha => either(450, 451),
        BlockCoding::EacRed { is_signed: false } => 427,
        BlockCoding::EacRed { is_signed: true } => 429,
        BlockCoding::EacRedGreen { is_signed: false } => 428,
        BlockCoding::EacRedGreen { is_signed: true } => 430,
        BlockCoding::Astc { .. } if generation >= Generation::Gfx12Half => return None,
        BlockCoding::Astc { is_high: true } if generation < Generation::Gfx11 => return None,
        BlockCoding::Astc { is_high: true } => 832 + astc_place(layout.block),
        BlockCoding::Astc { is_high: false } => either(576, 512) + astc_place(layout.block),
    })
}

/// How the hardware sees a format, for the part of its texels that is asked for.
pub(super) fn surface_format(
    format: Format,
    is_stencil: bool,
    generation: Generation,
) -> Option<SurfaceFormat> {
    use Format as F;
    let since = |first: Generation, own: SurfaceFormat| (generation >= first).then_some(own);
    let is_half = generation >= Generation::Gfx12Half;
    Some(match format {
        F::R8Unorm => known(320),
        F::R8Snorm => known(321),
        F::R8Sint => whole(322),
        F::R8Uint => whole(323),
        F::R8Srgb => SurfaceFormat {
            order: Order::Grey,
            ..sampled(332)
        },
        F::Rg8Unorm => known(262),
        F::Rg8Snorm => known(263),
        F::Rg8Sint => whole(264),
        F::Rg8Uint => whole(265),
        F::Rg8Srgb => SurfaceFormat {
            order: Order::GreyAndAlpha,
            ..sampled(280)
        },
        F::Rgba8Unorm => known(199),
        F::Rgba8Srgb => drawn(200, Order::AsItIs),
        F::Rgba8Snorm => known(201),
        F::Rgba8Sint => whole(202),
        F::Rgba8Uint => whole(203),
        F::Bgra8Unorm => SurfaceFormat {
            is_written: is_half,
            ..known(192)
        },
        F::Bgra8Srgb => drawn(193, Order::AsItIs),
        F::R16Unorm => known(266),
        F::R16Snorm => known(267),
        F::R16Sint => whole(268),
        F::R16Uint => whole(269),
        F::R16Float => known(270),
        F::Rg16Unorm => known(204),
        F::Rg16Snorm => known(205),
        F::Rg16Sint => whole(206),
        F::Rg16Uint => whole(207),
        F::Rg16Float => known(208),
        F::Rgba16Unorm => known(128),
        F::Rgba16Snorm => known(129),
        F::Rgba16Sint => whole(130),
        F::Rgba16Uint => whole(131),
        F::Rgba16Float => known(132),
        F::R32Sint => whole(214),
        F::R32Uint => whole(215),
        F::R32Float => known(216),
        F::Rg32Float => known(133),
        F::Rg32Sint => whole(134),
        F::Rg32Uint => whole(135),
        F::Rgb32Float => sampled(64),
        F::Rgb32Sint | F::Rgb32Uint => SurfaceFormat {
            is_filtered: false,
            ..sampled(if format == F::Rgb32Sint { 65 } else { 66 })
        },
        F::Rgba32Float => known(0),
        F::Rgba32Sint => whole(1),
        F::Rgba32Uint => whole(2),
        F::R64Uint | F::R64Sint => return None,
        F::Rgb10A2Unorm => known(194),
        F::Rgb10A2Uint => whole(196),
        F::Bgr10A2Unorm => drawn(209, Order::AsItIs),
        F::Bgr10A2Uint => SurfaceFormat {
            order: Order::Turned,
            is_written: false,
            ..whole(196)
        },
        F::Rg11B10Float => known(211),
        F::Rgb9E5Float => sampled(237),
        F::Rgb565Unorm => drawn(256, Order::Turned),
        F::Bgr565Unorm => drawn(256, Order::AsItIs),
        F::Rgb5A1Unorm => drawn(258, Order::Turned),
        F::Bgr5A1Unorm => drawn(258, Order::AsItIs),
        F::A1Bgr5Unorm => return since(Generation::Gfx12, drawn(292, Order::AsItIs)),
        F::Rgba4Unorm => drawn(260, Order::Turned),
        F::Bgra4Unorm => drawn(260, Order::AsItIs),
        F::A4Bgr4Unorm => SurfaceFormat {
            is_blended: generation >= Generation::Gfx12,
            ..drawn(293, Order::AsItIs)
        },
        _ if is_stencil => SurfaceFormat {
            is_filtered: false,
            ..sampled(323)
        },
        F::D16Unorm => sampled(266),
        F::X8D24Unorm | F::D24UnormS8Uint => sampled(217),
        F::D32Float | F::D32FloatS8Uint => sampled(216),
        _ => match format.layout().coding {
            Coding::Blocks(coding) => sampled(block_format(format, coding, generation)?),
            _ => return None,
        },
    })
}

/// What shaders write with where they convert the texels themselves.
pub(super) fn written_code(format: Format, code: u32, generation: Generation) -> u32 {
    const ONE_WORD: u32 = 215;
    let layout = format.layout();
    let Coding::Plain { fields } = layout.coding else {
        return code;
    };
    let kind = match layout.numbers {
        Numbers::Unorm | Numbers::Srgb => TexelKind::UnsignedNormalised,
        Numbers::Snorm => TexelKind::SignedNormalised,
        Numbers::Uint => TexelKind::Unsigned,
        Numbers::Sint => TexelKind::Signed,
        Numbers::Float => TexelKind::Float,
    };
    let texel = TexelFormat {
        components: fields.iter().filter(|field| field.bits > 0).count() as u8,
        bits: fields[0].bits,
        kind,
    };
    match surface_texel(generation, texel) {
        SurfaceTexel::Same => code,
        SurfaceTexel::OneWord => ONE_WORD,
        SurfaceTexel::Unsigned => match (texel.bits, texel.components) {
            (8, 1) => 323,
            (8, 2) => 265,
            (8, _) => 203,
            (_, 1) => 269,
            (_, 2) => 207,
            _ => 131,
        },
    }
}

/// How the depth unit calls a depth.
pub(super) fn depth_code(format: Format) -> Option<u32> {
    match format {
        Format::D32Float | Format::D32FloatS8Uint => Some(1),
        Format::X8D24Unorm | Format::D24UnormS8Uint => Some(3),
        Format::D16Unorm => Some(5),
        _ => None,
    }
}

/// What the unit that fetches vertices calls an attribute's format.
pub(super) fn fetched_code(format: &AttributeFormat) -> Option<u32> {
    use AttributeKind::{Float, Normalised, Scaled, Whole};
    let one_of = |codes: [u32; 6]| {
        let place = match format.kind {
            Normalised { is_signed } => usize::from(is_signed),
            Whole { is_signed } => 2 + usize::from(is_signed),
            Scaled { is_signed } => 4 + usize::from(is_signed),
            Float => return None,
        };
        Some(codes[place])
    };
    let with_floats = |float: u32, codes: [u32; 6]| match format.kind {
        Float => Some(float),
        _ => one_of(codes),
    };
    match (format.layout, format.components, format.is_reversed) {
        (AttributeLayout::Eight, 4, true) => match format.kind {
            Normalised { is_signed: false } => Some(192),
            _ => None,
        },
        (AttributeLayout::Tens, _, true) => one_of([209, 439, 442, 443, 440, 441]),
        (_, _, true) => None,
        (AttributeLayout::Eight, 1, _) => one_of([320, 321, 323, 322, 330, 329]),
        (AttributeLayout::Eight, 2, _) => one_of([262, 263, 265, 264, 285, 284]),
        (AttributeLayout::Eight, 3, _) => one_of([403, 404, 456, 457, 406, 405]),
        (AttributeLayout::Eight, ..) => one_of([199, 201, 203, 202, 245, 244]),
        (AttributeLayout::Sixteen, 1, _) => with_floats(270, [266, 267, 269, 268, 287, 286]),
        (AttributeLayout::Sixteen, 2, _) => with_floats(208, [204, 205, 207, 206, 247, 246]),
        (AttributeLayout::Sixteen, 3, _) => with_floats(411, [412, 413, 432, 433, 415, 414]),
        (AttributeLayout::Sixteen, ..) => with_floats(132, [128, 129, 131, 130, 148, 147]),
        (AttributeLayout::ThirtyTwo, 1, _) => with_floats(216, [241, 242, 215, 214, 249, 248]),
        (AttributeLayout::ThirtyTwo, 2, _) => with_floats(133, [139, 140, 135, 134, 150, 149]),
        (AttributeLayout::ThirtyTwo, 3, _) => with_floats(64, [67, 68, 66, 65, 70, 69]),
        (AttributeLayout::ThirtyTwo, ..) => with_floats(0, [3, 4, 2, 1, 8, 7]),
        (AttributeLayout::Tens, ..) => one_of([194, 435, 196, 438, 436, 437]),
        (AttributeLayout::Elevens, ..) => matches!(format.kind, Float).then_some(211),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_have_their_places_by_size() {
        let of = |format| {
            surface_format(format, false, Generation::Gfx11)
                .unwrap()
                .code
        };
        assert_eq!(of(Format::Astc4x4Unorm), 576);
        assert_eq!(of(Format::Astc8x5Srgb), 545);
        assert_eq!(of(Format::Astc12x10Float), 894);
        assert_eq!(of(Format::Bc7Srgb), 419);
        let late = surface_format(Format::Astc4x4Unorm, false, Generation::Gfx12Half);
        assert_eq!(late, None);
    }

    #[test]
    fn texels_that_shaders_convert_are_whole_numbers() {
        let of = |format, generation| {
            let own = surface_format(format, false, generation).unwrap();
            written_code(format, own.code, generation)
        };
        assert_eq!(of(Format::Rgba8Unorm, Generation::Gfx9), 203);
        assert_eq!(of(Format::Rgba8Unorm, Generation::Gfx11), 199);
        assert_eq!(of(Format::Rg11B10Float, Generation::Gfx12), 215);
        assert_eq!(of(Format::Rg11B10Float, Generation::Xe2), 211);
        assert_eq!(of(Format::R32Float, Generation::Gfx9), 216);
    }

    #[test]
    fn formats_of_missing_order_are_turned() {
        let own = surface_format(Format::Rgb565Unorm, false, Generation::Gfx9).unwrap();
        assert_eq!(own.order.place(Source::Red), Source::Blue);
        assert_eq!(own.order.place(Source::Alpha), Source::Alpha);
        let grey = surface_format(Format::Rg8Srgb, false, Generation::Gfx9).unwrap();
        let all = [Source::Red, Source::Green, Source::Blue, Source::Alpha];
        assert_eq!(
            all.map(|source| grey.order.place(source)),
            [Source::Red, Source::Alpha, Source::Zero, Source::One]
        );
    }
}
