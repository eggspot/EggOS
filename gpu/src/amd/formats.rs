//! What the formats are called by AMD's GPUs: by the units that read images, by those that write
//! colours, depths and stencils, and by the shaders that fetch vertices.

use crate::format::{BlockCoding, Coding, Field, Format, Numbers};
use eggos_shader_compiler::amd::{ColourExport, Generation};
use eggos_shader_compiler::attributes::{AttributeFormat, AttributeKind, AttributeLayout};

/// The sizes of the numbers of a texel, from the lowest bit on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sizes {
    Eight(u8),
    Sixteen(u8),
    ThirtyTwo(u8),
    /// 11, 11 and 10 bits.
    Elevens,
    /// Three of ten bits, then one of two.
    Tens,
    /// 5, 6 and 5 bits.
    FiveSixFive,
    /// Three of five bits, then one of one, and the other way round.
    FivesThenOne,
    OneThenFives,
    Fours,
}

/// The place of a channel among those of the texel, by its lowest bit.
fn rank(fields: &[Field; 4], channel: usize) -> Option<u8> {
    let own = fields[channel];
    (own.bits > 0).then(|| {
        fields
            .iter()
            .filter(|other| other.bits > 0 && other.first < own.first)
            .count() as u8
    })
}

fn sizes(fields: &[Field; 4]) -> Option<Sizes> {
    let mut bits = [0u8; 4];
    for channel in 0..4 {
        if let Some(place) = rank(fields, channel) {
            bits[usize::from(place)] = fields[channel].bits;
        }
    }
    let count = bits.iter().filter(|bits| **bits > 0).count() as u8;
    Some(match bits {
        [8, 8 | 0, 8 | 0, 8 | 0] if count != 3 => Sizes::Eight(count),
        [16, 16 | 0, 16 | 0, 16 | 0] if count != 3 => Sizes::Sixteen(count),
        [32, 32 | 0, 32 | 0, 32 | 0] => Sizes::ThirtyTwo(count),
        [64, 0, 0, 0] => Sizes::ThirtyTwo(2),
        [11, 11, 10, 0] => Sizes::Elevens,
        [10, 10, 10, 2] => Sizes::Tens,
        [5, 6, 5, 0] => Sizes::FiveSixFive,
        [5, 5, 5, 1] => Sizes::FivesThenOne,
        [1, 5, 5, 5] => Sizes::OneThenFives,
        [4, 4, 4, 4] => Sizes::Fours,
        _ => return None,
    })
}

/// A format for the units that read images and typed buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReadFormat {
    /// One number since RDNA; before that the layout, and the numbers after 6 bits.
    pub code: u32,
}

/// What the numbers mean, in the order in which most layouts have their codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Meaning {
    Unorm,
    Snorm,
    UnsignedScaled,
    SignedScaled,
    Uint,
    Sint,
    Float,
    Srgb,
}

impl Meaning {
    const fn of(numbers: Numbers) -> Self {
        match numbers {
            Numbers::Unorm => Self::Unorm,
            Numbers::Snorm => Self::Snorm,
            Numbers::Uint => Self::Uint,
            Numbers::Sint => Self::Sint,
            Numbers::Float => Self::Float,
            Numbers::Srgb => Self::Srgb,
        }
    }

    /// Its own code before RDNA.
    const fn old(self) -> u32 {
        match self {
            Self::Unorm => 0,
            Self::Snorm => 1,
            Self::UnsignedScaled => 2,
            Self::SignedScaled => 3,
            Self::Uint => 4,
            Self::Sint => 5,
            Self::Float => 7,
            Self::Srgb => 9,
        }
    }
}

const fn old_layout(sizes: Sizes) -> u32 {
    match sizes {
        Sizes::Eight(1) => 1,
        Sizes::Sixteen(1) => 2,
        Sizes::Eight(2) => 3,
        Sizes::ThirtyTwo(1) => 4,
        Sizes::Sixteen(2) => 5,
        Sizes::Elevens => 6,
        Sizes::Tens => 9,
        Sizes::Eight(_) => 10,
        Sizes::ThirtyTwo(2) => 11,
        Sizes::Sixteen(_) => 12,
        Sizes::ThirtyTwo(3) => 13,
        Sizes::ThirtyTwo(_) => 14,
        Sizes::FiveSixFive => 16,
        Sizes::FivesThenOne => 17,
        Sizes::OneThenFives => 18,
        Sizes::Fours => 19,
    }
}

/// The code of a layout with its numbers since RDNA; RDNA 3 closed gaps in the list.
fn new_code(sizes: Sizes, meaning: Meaning, is_late: bool) -> Option<u32> {
    let after = |first: u32| {
        Some(match meaning {
            Meaning::Unorm => first,
            Meaning::Snorm => first + 1,
            Meaning::UnsignedScaled => first + 2,
            Meaning::SignedScaled => first + 3,
            Meaning::Uint => first + 4,
            Meaning::Sint => first + 5,
            Meaning::Float => first + 6,
            Meaning::Srgb => return None,
        })
    };
    let whole = |first: u32| match meaning {
        Meaning::Uint => Some(first),
        Meaning::Sint => Some(first + 1),
        Meaning::Float => Some(first + 2),
        _ => None,
    };
    let either = |early: u32, late: u32| if is_late { late } else { early };
    let only =
        |wanted: Meaning, early: u32, late: u32| (meaning == wanted).then(|| either(early, late));
    match (sizes, meaning) {
        (Sizes::Eight(count), Meaning::Srgb) => {
            let place = u32::from(count.min(3)) - 1;
            Some(either(128, 64) + place)
        }
        (Sizes::Eight(_), Meaning::Float) => None,
        (Sizes::Eight(1), _) => after(1),
        (Sizes::Sixteen(1), _) => after(7),
        (Sizes::Eight(2), _) => after(14),
        (Sizes::ThirtyTwo(1), _) => whole(20),
        (Sizes::Sixteen(2), _) => after(23),
        (Sizes::Elevens, _) => only(Meaning::Float, 36, 30),
        (Sizes::Tens, Meaning::Float) => None,
        (Sizes::Tens, _) => after(either(50, 36)),
        (Sizes::Eight(_), _) => after(either(56, 42)),
        (Sizes::ThirtyTwo(2), _) => whole(either(62, 48)),
        (Sizes::Sixteen(_), _) => after(either(65, 51)),
        (Sizes::ThirtyTwo(3), _) => whole(either(72, 58)),
        (Sizes::ThirtyTwo(_), _) => whole(either(75, 61)),
        (Sizes::FiveSixFive, _) => only(Meaning::Unorm, 133, 68),
        (Sizes::FivesThenOne, _) => only(Meaning::Unorm, 134, 69),
        (Sizes::OneThenFives, _) => only(Meaning::Unorm, 135, 70),
        (Sizes::Fours, _) => only(Meaning::Unorm, 136, 71),
    }
}

const fn old_code(layout: u32, numbers: u32) -> u32 {
    layout | numbers << 6
}

fn is_old(generation: Generation) -> bool {
    generation == Generation::Gfx9
}

fn is_late(generation: Generation) -> bool {
    generation >= Generation::Gfx11
}

fn code_of(sizes: Sizes, meaning: Meaning, generation: Generation) -> Option<u32> {
    if is_old(generation) {
        let is_whole_only = matches!(sizes, Sizes::ThirtyTwo(_));
        let is_known = match meaning {
            Meaning::Srgb => matches!(sizes, Sizes::Eight(_)),
            Meaning::Float => !matches!(sizes, Sizes::Eight(_) | Sizes::Tens),
            Meaning::Uint | Meaning::Sint => !matches!(sizes, Sizes::Elevens),
            _ => !is_whole_only && sizes != Sizes::Elevens,
        };
        return is_known.then(|| old_code(old_layout(sizes), meaning.old()));
    }
    new_code(sizes, meaning, is_late(generation))
}

/// How a unit reads a format, for the part of its texels that is asked for.
pub(super) fn read_format(
    format: Format,
    is_stencil: bool,
    generation: Generation,
) -> Option<ReadFormat> {
    let layout = format.layout();
    let meaning = Meaning::of(layout.numbers);
    let early_or_late = |early, late| if is_late(generation) { late } else { early };
    let code = match layout.coding {
        Coding::Plain { fields } => code_of(sizes(&fields)?, meaning, generation)?,
        Coding::SharedExponent if is_old(generation) => old_code(34, Meaning::Float.old()),
        Coding::SharedExponent => early_or_late(132, 67),
        Coding::DepthStencil { .. } if is_stencil => {
            code_of(Sizes::Eight(1), Meaning::Uint, generation)?
        }
        Coding::DepthStencil { depth, .. } => match depth?.bits {
            16 => code_of(Sizes::Sixteen(1), Meaning::Unorm, generation)?,
            24 if is_old(generation) => old_code(20, Meaning::Unorm.old()),
            24 => early_or_late(141, 76),
            _ => code_of(Sizes::ThirtyTwo(1), Meaning::Float, generation)?,
        },
        Coding::Blocks(coding) => {
            let is_srgb = layout.numbers == Numbers::Srgb;
            let (place, second) = match coding {
                BlockCoding::Bc1 { .. } => (0, is_srgb),
                BlockCoding::Bc2 => (1, is_srgb),
                BlockCoding::Bc3 => (2, is_srgb),
                BlockCoding::Bc4 { is_signed } => (3, is_signed),
                BlockCoding::Bc5 { is_signed } => (4, is_signed),
                BlockCoding::Bc6 { is_signed } => (5, is_signed),
                BlockCoding::Bc7 => (6, is_srgb),
                _ => return None,
            };
            if is_old(generation) {
                let numbers = match (is_srgb, second) {
                    (true, _) => Meaning::Srgb,
                    (false, true) => Meaning::Snorm,
                    (false, false) => Meaning::Unorm,
                };
                old_code(35 + place, numbers.old())
            } else {
                early_or_late(169, 109) + 2 * place + u32::from(second)
            }
        }
    };
    Some(ReadFormat { code })
}

/// Where a shader finds red, green, blue and alpha: a code for each, as descriptors have it.
pub(super) mod select {
    pub(crate) const ZERO: u32 = 0;
    pub(crate) const ONE: u32 = 1;
    pub(crate) const FIRST: u32 = 4;
}

/// Where a texel's channels are among its numbers.
pub(super) fn channel_places(format: Format) -> [u32; 4] {
    let missing = [select::ZERO, select::ZERO, select::ZERO, select::ONE];
    let layout = format.layout();
    match layout.coding {
        Coding::Plain { fields } => core::array::from_fn(|channel| {
            rank(&fields, channel)
                .map_or(missing[channel], |place| select::FIRST + u32::from(place))
        }),
        Coding::DepthStencil { .. } => [select::FIRST, 0, 0, 1],
        Coding::SharedExponent => [4, 5, 6, 1],
        Coding::Blocks(coding) => match coding {
            BlockCoding::Bc1 { has_alpha: false } | BlockCoding::Bc6 { .. } => [4, 5, 6, 1],
            BlockCoding::Bc4 { .. } => [4, 0, 0, 1],
            BlockCoding::Bc5 { .. } => [4, 5, 0, 1],
            _ => [4, 5, 6, 7],
        },
    }
}

/// A format for the units that write colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WrittenFormat {
    pub layout: u32,
    pub numbers: u32,
    /// How the channels are turned round.
    pub swap: u32,
    pub export: ColourExport,
    /// Whether it can be blended.
    pub is_blended: bool,
    /// Whether an alpha that isn't there has to read as one.
    pub has_no_alpha: bool,
}

pub(super) fn written_format(format: Format, generation: Generation) -> Option<WrittenFormat> {
    let own = format.layout();
    let (fields, sizes) = match own.coding {
        Coding::Plain { fields } => (fields, sizes(&fields)?),
        Coding::SharedExponent if generation >= Generation::Gfx10_3 => {
            return Some(WrittenFormat {
                layout: 24,
                numbers: 7,
                swap: 0,
                export: ColourExport::Half,
                is_blended: true,
                has_no_alpha: true,
            });
        }
        _ => return None,
    };
    if own.bytes == 12 || fields[0].bits == 64 {
        return None;
    }
    let layout = old_layout(sizes);
    let numbers = match own.numbers {
        Numbers::Unorm => 0,
        Numbers::Snorm => 1,
        Numbers::Uint => 4,
        Numbers::Sint => 5,
        Numbers::Srgb => 6,
        Numbers::Float => 7,
    };
    const AS_IT_IS: u32 = 0;
    const RED_AND_BLUE: u32 = 1;
    const ALL_ROUND: u32 = 2;
    const ALPHA_FIRST: u32 = 3;
    let swap = match [0, 1, 2, 3].map(|channel| rank(&fields, channel)) {
        [Some(0), ..] => AS_IT_IS,
        [Some(2), Some(1), Some(0), Some(3)] => RED_AND_BLUE,
        [Some(2), Some(1), Some(0), None] => ALL_ROUND,
        [Some(3), Some(2), Some(1), Some(0)] => ALL_ROUND,
        [Some(1), Some(2), Some(3), Some(0)] => ALPHA_FIRST,
        _ => return None,
    };
    let export = match (sizes, own.numbers) {
        (Sizes::ThirtyTwo(1), _) => ColourExport::Red32,
        (Sizes::ThirtyTwo(2), _) => ColourExport::RedGreen32,
        (Sizes::ThirtyTwo(_), _) => ColourExport::All32,
        (_, Numbers::Uint) => ColourExport::Uint16,
        (_, Numbers::Sint) => ColourExport::Sint16,
        (Sizes::Sixteen(_), Numbers::Unorm) => ColourExport::Unorm16,
        (Sizes::Sixteen(_), Numbers::Snorm) => ColourExport::Snorm16,
        _ => ColourExport::Half,
    };
    Some(WrittenFormat {
        layout,
        numbers,
        swap,
        export,
        is_blended: !matches!(own.numbers, Numbers::Uint | Numbers::Sint),
        has_no_alpha: fields[3].bits == 0,
    })
}

/// How a colour leaves the shader where it is blended or its alpha counts.
pub(super) fn careful_export(
    export: ColourExport,
    needs_alpha: bool,
    blends: bool,
) -> ColourExport {
    match export {
        ColourExport::Red32 if needs_alpha => ColourExport::RedAlpha32,
        ColourExport::RedGreen32 if needs_alpha => ColourExport::All32,
        ColourExport::Unorm16 | ColourExport::Snorm16 if blends => ColourExport::All32,
        other => other,
    }
}

/// The code of a depth's layout, and how a bias counts in it: the bits of its numbers, and
/// whether they are floats.
pub(super) fn depth_format(format: Format, generation: Generation) -> Option<(u32, u8, bool)> {
    let Coding::DepthStencil { depth, .. } = format.layout().coding else {
        return None;
    };
    match depth.map_or(0, |depth| depth.bits) {
        0 => Some((0, 0, false)),
        16 => Some((1, 16, false)),
        24 if generation < Generation::Gfx12 => Some((2, 24, false)),
        24 => None,
        _ => Some((3, 23, true)),
    }
}

/// An attribute's format and where its components are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FetchedFormat {
    pub code: u32,
    pub places: [u32; 4],
    /// The bytes that a vertex has of it.
    pub bytes: u32,
}

pub(super) fn fetched_format(
    format: &AttributeFormat,
    generation: Generation,
) -> Option<FetchedFormat> {
    let count = format.components.clamp(1, 4);
    let rounded = if count == 3 { 4 } else { count };
    let sizes = match format.layout {
        AttributeLayout::Eight => Sizes::Eight(rounded),
        AttributeLayout::Sixteen => Sizes::Sixteen(rounded),
        AttributeLayout::ThirtyTwo => Sizes::ThirtyTwo(count),
        AttributeLayout::Tens => Sizes::Tens,
        AttributeLayout::Elevens => Sizes::Elevens,
    };
    let meaning = match format.kind {
        AttributeKind::Float => Meaning::Float,
        AttributeKind::Normalised { is_signed: false } => Meaning::Unorm,
        AttributeKind::Normalised { is_signed: true } => Meaning::Snorm,
        AttributeKind::Whole { is_signed: false } => Meaning::Uint,
        AttributeKind::Whole { is_signed: true } => Meaning::Sint,
        AttributeKind::Scaled { is_signed: false } => Meaning::UnsignedScaled,
        AttributeKind::Scaled { is_signed: true } => Meaning::SignedScaled,
    };
    let bytes = match format.layout {
        AttributeLayout::Tens | AttributeLayout::Elevens => 4,
        layout => layout.bytes() * u32::from(count),
    };
    let mut places = core::array::from_fn(|channel| match channel < usize::from(count) {
        true => select::FIRST + channel as u32,
        false if channel == 3 => select::ONE,
        false => select::ZERO,
    });
    if format.is_reversed {
        places.swap(0, 2);
    }
    Some(FetchedFormat {
        code: code_of(sizes, meaning, generation)?,
        places,
        bytes,
    })
}

/// The bits of a buffer's descriptor that say its format, or how one of bytes is read.
pub(super) fn buffer_bits(code: u32, places: [u32; 4], generation: Generation) -> u32 {
    let [red, green, blue, alpha] = places;
    let selects = red | green << 3 | blue << 6 | alpha << 9;
    match is_old(generation) {
        true => selects | (code >> 6 & 7) << 12 | (code & 0xF) << 15,
        false => selects | code << 12,
    }
}

/// The format in which a buffer of bytes is described.
pub(super) fn word_format(generation: Generation) -> u32 {
    code_of(Sizes::ThirtyTwo(1), Meaning::Float, generation).unwrap_or(0)
}

/// Four floats, for the ring of attributes.
pub(super) fn four_floats(generation: Generation) -> u32 {
    code_of(Sizes::ThirtyTwo(4), Meaning::Float, generation).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(format: Format, generation: Generation) -> Option<u32> {
        read_format(format, false, generation).map(|own| own.code)
    }

    #[test]
    fn codes_are_those_of_the_register_lists() {
        for (format, old, early, late) in [
            (Format::Rgba8Unorm, 10, 56, 42),
            (Format::Bgra8Srgb, 10 | 9 << 6, 130, 66),
            (Format::Rgba16Float, 12 | 7 << 6, 71, 57),
            (Format::Rg32Uint, 11 | 4 << 6, 62, 48),
            (Format::Rgba32Sint, 14 | 5 << 6, 76, 62),
            (Format::Rgb10A2Uint, 9 | 4 << 6, 54, 40),
            (Format::Rg11B10Float, 6 | 7 << 6, 36, 30),
            (Format::Rgb9E5Float, 34 | 7 << 6, 132, 67),
            (Format::Bc1RgbaSrgb, 35 | 9 << 6, 170, 110),
            (Format::Bc6Sfloat, 40 | 1 << 6, 180, 120),
            (Format::Bc7Unorm, 41, 181, 121),
            (Format::D32Float, 4 | 7 << 6, 22, 22),
        ] {
            assert_eq!(code(format, Generation::Gfx9), Some(old), "{format:?}");
            assert_eq!(code(format, Generation::Gfx10_3), Some(early), "{format:?}");
            assert_eq!(code(format, Generation::Gfx12), Some(late), "{format:?}");
        }
        assert_eq!(code(Format::Astc4x4Unorm, Generation::Gfx11), None);
    }

    #[test]
    fn channels_are_found_where_they_lie() {
        assert_eq!(channel_places(Format::Bgra8Unorm), [6, 5, 4, 7]);
        assert_eq!(channel_places(Format::Rg16Float), [4, 5, 0, 1]);
        assert_eq!(channel_places(Format::Bc4Unorm), [4, 0, 0, 1]);
    }

    #[test]
    fn colours_leave_as_their_target_takes_them() {
        let generation = Generation::Gfx11;
        let own = |format| written_format(format, generation).unwrap();
        assert_eq!(own(Format::Bgra8Unorm).swap, 1);
        assert_eq!(own(Format::Bgr565Unorm).swap, 2);
        assert_eq!(own(Format::Rgba8Srgb).export, ColourExport::Half);
        assert_eq!(own(Format::R32Float).export, ColourExport::Red32);
        assert!(!own(Format::R32Uint).is_blended);
        assert_eq!(written_format(Format::Bc7Unorm, generation), None);
        let careful = careful_export(ColourExport::Red32, true, false);
        assert_eq!(careful, ColourExport::RedAlpha32);
    }

    #[test]
    fn three_small_numbers_are_fetched_as_four() {
        let format = AttributeFormat {
            kind: AttributeKind::Scaled { is_signed: true },
            layout: AttributeLayout::Sixteen,
            components: 3,
            is_reversed: false,
        };
        let own = fetched_format(&format, Generation::Gfx11).unwrap();
        assert_eq!((own.code, own.bytes), (54, 6));
        assert_eq!(own.places, [4, 5, 6, 1]);
    }
}
