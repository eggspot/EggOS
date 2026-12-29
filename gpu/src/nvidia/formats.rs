//! What the formats are called by NVIDIA's GPUs.

use crate::format::{BlockCoding, Coding, Format, Numbers};
use crate::image::Source;
use eggos_shader_compiler::attributes::{AttributeFormat, AttributeKind, AttributeLayout};

/// Which number of a texel, as the texture unit counts them, a channel is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    First,
    Second,
    Third,
    Fourth,
    Zero,
    One,
}

use Channel::{First, Fourth, One, Second, Third, Zero};

const RED: [Channel; 4] = [First, Zero, Zero, One];
const RED_GREEN: [Channel; 4] = [First, Second, Zero, One];
const RED_GREEN_BLUE: [Channel; 4] = [First, Second, Third, One];
const IN_ORDER: [Channel; 4] = [First, Second, Third, Fourth];
const BLUE_GREEN_RED: [Channel; 4] = [Third, Second, First, One];
const BLUE_FIRST: [Channel; 4] = [Third, Second, First, Fourth];
const ALPHA_FIRST: [Channel; 4] = [Fourth, Third, Second, First];
const ONLY_THE_SECOND: [Channel; 4] = [Second, Zero, Zero, One];

/// The kinds of numbers.
const SNORM: u32 = 1;
const UNORM: u32 = 2;
const SINT: u32 = 3;
const UINT: u32 = 4;
const FLOAT: u32 = 7;

/// A format as the units of the hardware see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TexelFormat {
    /// How the numbers lie in a texel, and what kind each is.
    sizes: u32,
    numbers: [u32; 4],
    channels: [Channel; 4],
    /// What it is called as a target, if it can be one.
    pub target: Option<u32>,
    pub is_filtered: bool,
    pub is_written: bool,
}

impl TexelFormat {
    pub(super) const fn is_blended(&self) -> bool {
        self.target.is_some() && self.is_filtered
    }

    /// The first word of a header, for a view whose channels come from `sources`.
    pub(super) fn word(&self, sources: [Source; 4]) -> u32 {
        const WHOLE_ONE: u32 = 6;
        const FLOAT_ONE: u32 = 7;
        let is_whole = matches!(self.numbers[0], SINT | UINT);
        let code = |channel: Channel| match channel {
            Zero => 0,
            First => 2,
            Second => 3,
            Third => 4,
            Fourth => 5,
            One if is_whole => WHOLE_ONE,
            One => FLOAT_ONE,
        };
        let from = |source: Source| match source {
            Source::Red => self.channels[0],
            Source::Green => self.channels[1],
            Source::Blue => self.channels[2],
            Source::Alpha => self.channels[3],
            Source::Zero => Zero,
            Source::One => One,
        };
        let mut word = self.sizes;
        for (place, (number, source)) in (0..).zip(self.numbers.into_iter().zip(sources)) {
            word |= number << (7 + 3 * place) | code(from(source)) << (19 + 3 * place);
        }
        word
    }
}

const fn numbers_of(numbers: Numbers) -> u32 {
    match numbers {
        Numbers::Unorm | Numbers::Srgb => UNORM,
        Numbers::Snorm => SNORM,
        Numbers::Uint => UINT,
        Numbers::Sint => SINT,
        Numbers::Float => FLOAT,
    }
}

fn block_sizes(coding: BlockCoding) -> Option<(u32, [Channel; 4])> {
    Some(match coding {
        BlockCoding::Bc1 { has_alpha: false } => (0x24, RED_GREEN_BLUE),
        BlockCoding::Bc1 { has_alpha: true } => (0x24, IN_ORDER),
        BlockCoding::Bc2 => (0x25, IN_ORDER),
        BlockCoding::Bc3 => (0x26, IN_ORDER),
        BlockCoding::Bc4 { .. } => (0x27, RED),
        BlockCoding::Bc5 { .. } => (0x28, RED_GREEN),
        BlockCoding::Bc6 { is_signed: true } => (0x10, RED_GREEN_BLUE),
        BlockCoding::Bc6 { is_signed: false } => (0x11, RED_GREEN_BLUE),
        BlockCoding::Bc7 => (0x17, IN_ORDER),
        _ => return None,
    })
}

/// How the units see a format, or its stencil alone.
pub(super) fn texel_format(format: Format, is_stencil: bool) -> Option<TexelFormat> {
    use Format as F;
    let layout = format.layout();
    let number = numbers_of(layout.numbers);
    let own = |sizes: u32, channels: [Channel; 4], target: u32| TexelFormat {
        sizes,
        numbers: [number; 4],
        channels,
        target: (target != 0).then_some(target),
        is_filtered: !matches!(number, SINT | UINT),
        is_written: target != 0 && layout.numbers != Numbers::Srgb,
    };
    let drawn = |sizes: u32, channels: [Channel; 4], target: u32| TexelFormat {
        is_written: false,
        ..own(sizes, channels, target)
    };
    let sampled = |sizes: u32, channels: [Channel; 4]| own(sizes, channels, 0);
    let depth = |sizes: u32, second: u32| TexelFormat {
        numbers: [number, second, second, second],
        ..sampled(sizes, RED)
    };
    let stencil = |sizes: u32, channels: [Channel; 4]| TexelFormat {
        numbers: [UINT; 4],
        is_filtered: false,
        ..sampled(sizes, channels)
    };
    Some(match format {
        F::R8Unorm => own(0x1D, RED, 0xF3),
        F::R8Snorm => own(0x1D, RED, 0xF4),
        F::R8Sint => own(0x1D, RED, 0xF5),
        F::R8Uint => own(0x1D, RED, 0xF6),
        F::R8Srgb => sampled(0x1D, RED),
        F::Rg8Unorm => own(0x18, RED_GREEN, 0xEA),
        F::Rg8Snorm => own(0x18, RED_GREEN, 0xEB),
        F::Rg8Sint => own(0x18, RED_GREEN, 0xEC),
        F::Rg8Uint => own(0x18, RED_GREEN, 0xED),
        F::Rgba8Unorm => own(0x08, IN_ORDER, 0xD5),
        F::Rgba8Srgb => own(0x08, IN_ORDER, 0xD6),
        F::Rgba8Snorm => own(0x08, IN_ORDER, 0xD7),
        F::Rgba8Sint => own(0x08, IN_ORDER, 0xD8),
        F::Rgba8Uint => own(0x08, IN_ORDER, 0xD9),
        F::Bgra8Unorm => own(0x08, BLUE_FIRST, 0xCF),
        F::Bgra8Srgb => own(0x08, BLUE_FIRST, 0xD0),
        F::R16Unorm => own(0x1B, RED, 0xEE),
        F::R16Snorm => own(0x1B, RED, 0xEF),
        F::R16Sint => own(0x1B, RED, 0xF0),
        F::R16Uint => own(0x1B, RED, 0xF1),
        F::R16Float => own(0x1B, RED, 0xF2),
        F::Rg16Unorm => own(0x0C, RED_GREEN, 0xDA),
        F::Rg16Snorm => own(0x0C, RED_GREEN, 0xDB),
        F::Rg16Sint => own(0x0C, RED_GREEN, 0xDC),
        F::Rg16Uint => own(0x0C, RED_GREEN, 0xDD),
        F::Rg16Float => own(0x0C, RED_GREEN, 0xDE),
        F::Rgba16Unorm => own(0x03, IN_ORDER, 0xC6),
        F::Rgba16Snorm => own(0x03, IN_ORDER, 0xC7),
        F::Rgba16Sint => own(0x03, IN_ORDER, 0xC8),
        F::Rgba16Uint => own(0x03, IN_ORDER, 0xC9),
        F::Rgba16Float => own(0x03, IN_ORDER, 0xCA),
        F::R32Sint => own(0x0F, RED, 0xE3),
        F::R32Uint => own(0x0F, RED, 0xE4),
        F::R32Float => own(0x0F, RED, 0xE5),
        F::Rg32Float => own(0x04, RED_GREEN, 0xCB),
        F::Rg32Sint => own(0x04, RED_GREEN, 0xCC),
        F::Rg32Uint => own(0x04, RED_GREEN, 0xCD),
        F::Rgb32Float | F::Rgb32Sint | F::Rgb32Uint => sampled(0x02, RED_GREEN_BLUE),
        F::Rgba32Float => own(0x01, IN_ORDER, 0xC0),
        F::Rgba32Sint => own(0x01, IN_ORDER, 0xC1),
        F::Rgba32Uint => own(0x01, IN_ORDER, 0xC2),
        F::Rgb10A2Unorm => own(0x09, IN_ORDER, 0xD1),
        F::Rgb10A2Uint => own(0x09, IN_ORDER, 0xD2),
        F::Bgr10A2Unorm => drawn(0x09, BLUE_FIRST, 0xDF),
        F::Bgr10A2Uint => sampled(0x09, BLUE_FIRST),
        F::Rg11B10Float => own(0x21, RED_GREEN_BLUE, 0xE0),
        F::Rgb9E5Float => sampled(0x20, RED_GREEN_BLUE),
        F::Rgb565Unorm => sampled(0x15, RED_GREEN_BLUE),
        F::Bgr565Unorm => drawn(0x15, BLUE_GREEN_RED, 0xE8),
        F::Rgb5A1Unorm => sampled(0x14, IN_ORDER),
        F::Bgr5A1Unorm => drawn(0x14, BLUE_FIRST, 0xE9),
        F::A1Bgr5Unorm => sampled(0x13, ALPHA_FIRST),
        F::Rgba4Unorm => sampled(0x12, IN_ORDER),
        F::Bgra4Unorm => sampled(0x12, BLUE_FIRST),
        F::A4Bgr4Unorm => sampled(0x12, ALPHA_FIRST),
        F::S8Uint => stencil(0x1D, RED),
        F::D24UnormS8Uint if is_stencil => stencil(0x0D, ONLY_THE_SECOND),
        F::D32FloatS8Uint if is_stencil => stencil(0x05, ONLY_THE_SECOND),
        F::D16Unorm => depth(0x3A, UNORM),
        F::X8D24Unorm => depth(0x2A, UINT),
        F::D24UnormS8Uint => depth(0x2B, UINT),
        F::D32Float => depth(0x2F, FLOAT),
        F::D32FloatS8Uint => depth(0x30, UINT),
        _ => match layout.coding {
            Coding::Blocks(coding) => {
                let (sizes, channels) = block_sizes(coding)?;
                sampled(sizes, channels)
            }
            _ => return None,
        },
    })
}

/// What the depth unit calls a format.
pub(super) const fn depth_code(format: Format) -> Option<u32> {
    match format {
        Format::D32Float => Some(0x0A),
        Format::D16Unorm => Some(0x13),
        Format::X8D24Unorm => Some(0x15),
        Format::D24UnormS8Uint => Some(0x16),
        Format::S8Uint => Some(0x17),
        Format::D32FloatS8Uint => Some(0x19),
        _ => None,
    }
}

/// The kinds of pages: how the bytes in a tile lie.
pub(super) const KINDS: usize = 7;
pub(super) const ROWS: usize = 0;

/// The kind of the pages that an image in tiles needs.
pub(super) const fn page_kind(format: Format) -> usize {
    match format {
        Format::D16Unorm => 1,
        Format::S8Uint => 2,
        Format::X8D24Unorm | Format::D24UnormS8Uint => 3,
        Format::D32FloatS8Uint => 4,
        _ => 6,
    }
}

/// What the unit that fetches vertices calls an attribute's format: the bits of its word that
/// say so.
pub(super) fn fetched_bits(format: &AttributeFormat) -> Option<u32> {
    const IS_REVERSED: u32 = 1 << 31;
    let sizes = match (format.layout, format.components) {
        (AttributeLayout::Eight, 1) => 0x1D,
        (AttributeLayout::Eight, 2) => 0x18,
        (AttributeLayout::Eight, 3) => 0x13,
        (AttributeLayout::Eight, _) => 0x0A,
        (AttributeLayout::Sixteen, 1) => 0x1B,
        (AttributeLayout::Sixteen, 2) => 0x0F,
        (AttributeLayout::Sixteen, 3) => 0x05,
        (AttributeLayout::Sixteen, _) => 0x03,
        (AttributeLayout::ThirtyTwo, 1) => 0x12,
        (AttributeLayout::ThirtyTwo, 2) => 0x04,
        (AttributeLayout::ThirtyTwo, 3) => 0x02,
        (AttributeLayout::ThirtyTwo, _) => 0x01,
        (AttributeLayout::Tens, _) => 0x30,
        (AttributeLayout::Elevens, _) => 0x31,
    };
    let either = |is_signed: bool, signed: u32, unsigned: u32| match is_signed {
        true => signed,
        false => unsigned,
    };
    let numbers = match format.kind {
        AttributeKind::Normalised { is_signed } => either(is_signed, 1, 2),
        AttributeKind::Whole { is_signed } => either(is_signed, 3, 4),
        AttributeKind::Scaled { is_signed } => either(is_signed, 6, 5),
        AttributeKind::Float => 7,
    };
    let is_float = format.kind == AttributeKind::Float;
    let has_no_floats = matches!(
        format.layout,
        AttributeLayout::Eight | AttributeLayout::Tens
    );
    let is_known = match format.layout {
        AttributeLayout::Elevens => is_float && !format.is_reversed,
        _ => !(is_float && has_no_floats),
    };
    let turned = if format.is_reversed { IS_REVERSED } else { 0 };
    is_known.then_some(sizes << 21 | numbers << 27 | turned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::AS_IT_IS;

    #[test]
    fn headers_say_where_channels_come_from() {
        let own = texel_format(Format::Rgba8Unorm, false).unwrap();
        let numbers = 2 << 7 | 2 << 10 | 2 << 13 | 2 << 16;
        let order = 2 << 19 | 3 << 22 | 4 << 25 | 5 << 28;
        assert_eq!(own.word(AS_IT_IS), 8 | numbers | order);
        let red = texel_format(Format::R32Uint, false).unwrap();
        let word = red.word([Source::Red, Source::Green, Source::One, Source::Alpha]);
        assert_eq!(word >> 19, 2 | 6 << 6 | 6 << 9);
        assert!(!red.is_blended() && red.is_written);
    }

    #[test]
    fn stencils_are_the_second_number() {
        let both = Format::D24UnormS8Uint;
        let depth = texel_format(both, false).unwrap().word(AS_IT_IS);
        let stencil = texel_format(both, true).unwrap().word(AS_IT_IS);
        assert_eq!(
            (depth & 0x7F, depth >> 7 & 7, depth >> 19 & 7),
            (0x2B, 2, 2)
        );
        assert_eq!((stencil & 0x7F, stencil >> 7 & 7), (0x0D, 4));
        assert_eq!(stencil >> 19 & 7, 3);
    }

    #[test]
    fn every_target_can_be_sampled_and_blocks_only_that() {
        for &format in Format::ALL {
            let own = texel_format(format, false);
            let is_block = matches!(format.layout().coding, Coding::Blocks(_));
            assert!(!is_block || own.is_none_or(|own| own.target.is_none()));
            assert!(depth_code(format).is_none() || own.is_some());
        }
    }
}
