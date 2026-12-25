//! Texels as shaders see them, to and from the bytes of a format: for the software device, for
//! clears, and for copies that change the format.

use crate::blocks;
use crate::format::{Coding, Field, Format, Numbers};

/// Red, green, blue and alpha as a shader's four words: the bits of floats, or whole numbers.
pub type Texel = [u32; 4];

/// The most texels a block has.
pub const MOST_IN_BLOCK: usize = 144;

const ONE: u32 = 0x3F80_0000;

/// The float of `bits` bits, sixteen, eleven or ten, in `word`.
pub fn small_to_float(word: u32, bits: u8) -> f32 {
    let (sign, word, mantissa_bits) = match bits {
        16 => (word >> 15 & 1, word & 0x7FFF, 10),
        11 => (0, word & 0x7FF, 6),
        _ => (0, word & 0x3FF, 5),
    };
    const EXPONENT_MOST: u32 = 31;
    let exponent = word >> mantissa_bits;
    let mantissa = word & ((1 << mantissa_bits) - 1);
    let wide = mantissa << (23 - mantissa_bits);
    let magnitude = match exponent {
        0 => {
            let unit = f32::from_bits((127 - 14 - mantissa_bits) << 23);
            mantissa as f32 * unit
        }
        EXPONENT_MOST => f32::from_bits(0xFF << 23 | wide),
        _ => f32::from_bits((exponent + 127 - 15) << 23 | wide),
    };
    f32::from_bits(magnitude.to_bits() | sign << 31)
}

/// The nearest float of `bits` bits to `value`; those without a sign have zero for less.
pub fn float_to_small(value: f32, bits: u8) -> u32 {
    let (has_sign, mantissa_bits) = match bits {
        16 => (true, 10),
        11 => (false, 6),
        _ => (false, 5),
    };
    let word = value.to_bits();
    let sign = if has_sign { word >> 31 << 15 } else { 0 };
    let infinite = 31u32 << mantissa_bits;
    if value.is_nan() {
        return sign | infinite | 1 << (mantissa_bits - 1);
    }
    if !has_sign && word >> 31 != 0 {
        return 0;
    }
    let magnitude = word & 0x7FFF_FFFF;
    let exponent = (magnitude >> 23) as i32 - 127 + 15;
    if magnitude >= 0x7F80_0000 {
        return sign | infinite;
    }
    if exponent >= 31 {
        return sign | if has_sign { infinite } else { infinite - 1 };
    }
    let whole = magnitude & 0x7F_FFFF | 0x80_0000;
    let dropped = 23 - mantissa_bits
        + if exponent <= 0 {
            (1 - exponent) as u32
        } else {
            0
        };
    if dropped > 24 {
        return sign;
    }
    let kept = whole >> dropped;
    let rest = whole & ((1 << dropped) - 1);
    let half = 1 << (dropped - 1);
    let up = u32::from(rest > half || rest == half && kept & 1 != 0);
    let rounded = kept + up;
    let own = match exponent {
        ..=0 => rounded,
        _ => rounded + ((exponent as u32 - 1) << mantissa_bits),
    };
    sign | own.min(infinite)
}

/// The even brightness of a colour along sRGB's curve.
pub fn from_srgb(value: f32) -> f32 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        eggos_math::pow(f64::from(value + 0.055) / 1.055, 2.4) as f32
    }
}

/// The place along sRGB's curve of an even brightness.
pub fn to_srgb(value: f32) -> f32 {
    if value.is_nan() || value <= 0.0 {
        0.0
    } else if value < 0.003_130_8 {
        value * 12.92
    } else if value < 1.0 {
        (1.055 * eggos_math::pow(f64::from(value), 1.0 / 2.4) - 0.055) as f32
    } else {
        1.0
    }
}

const fn low_bits(bits: u8) -> u64 {
    match bits {
        64.. => u64::MAX,
        _ => (1 << bits) - 1,
    }
}

fn decode_number(word: u64, bits: u8, numbers: Numbers) -> u32 {
    let as_signed = |word: u64| -> i64 { (word << (64 - bits)) as i64 >> (64 - bits) };
    match numbers {
        Numbers::Uint => word as u32,
        Numbers::Sint => as_signed(word) as u32,
        Numbers::Unorm => (word as f32 / low_bits(bits) as f32).to_bits(),
        Numbers::Srgb => from_srgb(word as f32 / low_bits(bits) as f32).to_bits(),
        Numbers::Snorm => {
            let most = low_bits(bits - 1) as f32;
            (as_signed(word) as f32 / most).max(-1.0).to_bits()
        }
        Numbers::Float => match bits {
            32 => word as u32,
            _ => small_to_float(word as u32, bits).to_bits(),
        },
    }
}

fn round(value: f32) -> f64 {
    eggos_math::rint(f64::from(value))
}

fn encode_number(value: u32, bits: u8, numbers: Numbers) -> u64 {
    let float = f32::from_bits(value);
    let known = if float.is_nan() { 0.0 } else { float };
    match numbers {
        Numbers::Uint => u64::from(value).min(low_bits(bits)),
        Numbers::Sint => {
            let value = i64::from(value as i32);
            let most = low_bits(bits - 1) as i64;
            value.clamp(-most - 1, most) as u64 & low_bits(bits)
        }
        Numbers::Unorm => round(known.clamp(0.0, 1.0) * low_bits(bits) as f32) as u64,
        Numbers::Srgb => round(to_srgb(known) * low_bits(bits) as f32) as u64,
        Numbers::Snorm => {
            let scaled = round(known.clamp(-1.0, 1.0) * low_bits(bits - 1) as f32);
            scaled as i64 as u64 & low_bits(bits)
        }
        Numbers::Float => match bits {
            32 => u64::from(value),
            _ => u64::from(float_to_small(float, bits)),
        },
    }
}

/// How the numbers of a channel are: an alpha beside sRGB colours is even.
const fn numbers_of(numbers: Numbers, channel: usize) -> Numbers {
    match (numbers, channel) {
        (Numbers::Srgb, 3) => Numbers::Unorm,
        _ => numbers,
    }
}

fn gather(bytes: &[u8]) -> u128 {
    let mut whole = [0; 16];
    whole[..bytes.len()].copy_from_slice(bytes);
    u128::from_le_bytes(whole)
}

fn take(whole: u128, field: Field) -> u64 {
    (whole >> field.first) as u64 & low_bits(field.bits)
}

/// What a missing channel is: zero, or one for the alpha.
fn missing(format: Format) -> Texel {
    [0, 0, 0, if format.is_whole() { 1 } else { ONE }]
}

const SHARED_BIAS: i32 = 15;
const SHARED_BITS: i32 = 9;

fn power_of_two(exponent: i32) -> f32 {
    f32::from_bits(((exponent + 127) as u32) << 23)
}

fn decode_shared(word: u32) -> Texel {
    let scale = power_of_two((word >> 27) as i32 - SHARED_BIAS - SHARED_BITS);
    let part = |first: u32| ((word >> first & 0x1FF) as f32 * scale).to_bits();
    [part(0), part(9), part(18), ONE]
}

fn encode_shared(texel: Texel) -> u32 {
    const MOST: f32 = 65408.0;
    let parts = [0, 1, 2].map(|channel: usize| {
        let value = f32::from_bits(texel[channel]);
        if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, MOST)
        }
    });
    let largest = parts.iter().copied().fold(0.0f32, f32::max);
    let own = (largest.to_bits() >> 23) as i32 - 127;
    let mut exponent = own.max(-SHARED_BIAS - 1) + 1 + SHARED_BIAS;
    let scaled = |value: f32, exponent: i32| {
        round(value / power_of_two(exponent - SHARED_BIAS - SHARED_BITS)) as u32
    };
    if scaled(largest, exponent) == 1 << SHARED_BITS {
        exponent += 1;
    }
    let [red, green, blue] = parts.map(|part| scaled(part, exponent));
    red | green << 9 | blue << 18 | (exponent as u32) << 27
}

/// The texel in `bytes`, those of one texel of a format without blocks. A depth is red, or the
/// stencil where there is no depth.
pub fn decode(format: Format, bytes: &[u8]) -> Texel {
    let layout = format.layout();
    let whole = gather(&bytes[..layout.bytes as usize]);
    let mut texel = missing(format);
    match layout.coding {
        Coding::Plain { fields } => {
            for (channel, own) in fields.into_iter().enumerate() {
                if own.bits != 0 {
                    let numbers = numbers_of(layout.numbers, channel);
                    texel[channel] = decode_number(take(whole, own), own.bits, numbers);
                }
            }
        }
        Coding::SharedExponent => texel = decode_shared(whole as u32),
        Coding::DepthStencil { depth, stencil } => {
            texel[0] = match (depth, stencil) {
                (Some(own), _) => decode_number(take(whole, own), own.bits, layout.numbers),
                (None, Some(own)) => take(whole, own) as u32,
                (None, None) => 0,
            };
        }
        Coding::Blocks(_) => {
            let mut texels = [[0; 4]; MOST_IN_BLOCK];
            decode_block(format, bytes, &mut texels);
            texel = texels[0];
        }
    }
    texel
}

/// The stencil in `bytes`, those of one texel; zero for a format without one.
pub fn decode_stencil(format: Format, bytes: &[u8]) -> u32 {
    match format.layout().coding {
        Coding::DepthStencil {
            stencil: Some(own), ..
        } => take(gather(&bytes[..format.bytes() as usize]), own) as u32,
        _ => 0,
    }
}

/// Puts `texel` into `bytes`, those of one texel of a format without blocks. What the format
/// has beside a depth or a stencil stays.
pub fn encode(format: Format, texel: Texel, bytes: &mut [u8]) {
    let layout = format.layout();
    let bytes = &mut bytes[..layout.bytes as usize];
    let whole = match layout.coding {
        Coding::Plain { fields } => {
            let mut whole = 0;
            for (channel, own) in fields.into_iter().enumerate() {
                if own.bits != 0 {
                    let numbers = numbers_of(layout.numbers, channel);
                    let word = encode_number(texel[channel], own.bits, numbers);
                    whole |= u128::from(word) << own.first;
                }
            }
            whole
        }
        Coding::SharedExponent => u128::from(encode_shared(texel)),
        Coding::DepthStencil { depth, stencil } => {
            let (own, numbers) = match (depth, stencil) {
                (Some(own), _) => (own, layout.numbers),
                (None, Some(own)) => (own, Numbers::Uint),
                (None, None) => return,
            };
            let word = encode_number(texel[0], own.bits, numbers);
            replace(gather(bytes), own, word)
        }
        Coding::Blocks(_) => return,
    };
    bytes.copy_from_slice(&whole.to_le_bytes()[..bytes.len()]);
}

fn replace(whole: u128, own: Field, word: u64) -> u128 {
    let bits = u128::from(low_bits(own.bits)) << own.first;
    whole & !bits | u128::from(word) << own.first & bits
}

/// Changes the stencil bits of `mask` in `bytes`, those of one texel.
pub fn encode_stencil(format: Format, stencil: u8, mask: u8, bytes: &mut [u8]) {
    let Coding::DepthStencil {
        stencil: Some(own), ..
    } = format.layout().coding
    else {
        return;
    };
    let bytes = &mut bytes[..format.bytes() as usize];
    let whole = gather(bytes);
    let before = take(whole, own) as u8;
    let after = before & !mask | stencil & mask;
    let whole = replace(whole, own, after.into());
    bytes.copy_from_slice(&whole.to_le_bytes()[..bytes.len()]);
}

/// The texels of a block, row after row, in as many of `texels` as it has.
pub fn decode_block(format: Format, bytes: &[u8], texels: &mut [Texel; MOST_IN_BLOCK]) {
    let layout = format.layout();
    let Coding::Blocks(coding) = layout.coding else {
        texels[0] = decode(format, bytes);
        return;
    };
    let count = (layout.block[0] * layout.block[1]) as usize;
    let texels = &mut texels[..count];
    blocks::decode(coding, layout.block, bytes, texels);
    if layout.numbers == Numbers::Srgb {
        for texel in texels {
            for channel in &mut texel[..3] {
                *channel = from_srgb(f32::from_bits(*channel)).to_bits();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floats(numbers: [f32; 4]) -> Texel {
        numbers.map(f32::to_bits)
    }

    #[test]
    fn small_floats_go_both_ways() {
        for word in 0..0x8000u32 {
            for bits in [16, 11, 10] {
                let own = word & ((1 << bits) - 1);
                let value = small_to_float(own, bits);
                if !value.is_nan() {
                    assert_eq!(float_to_small(value, bits), own, "{bits} bits, {own:#x}");
                }
            }
        }
        assert_eq!(small_to_float(0xC000, 16), -2.0);
        assert_eq!(float_to_small(65520.0, 16), 0x7C00);
        assert_eq!(float_to_small(1.0 + 1.0 / 2048.0, 16), 0x3C00);
        assert_eq!(float_to_small(-3.0, 11), 0);
    }

    #[test]
    fn every_value_of_a_plain_format_comes_back() {
        for &format in Format::ALL {
            let layout = format.layout();
            if !matches!(layout.coding, Coding::Plain { .. }) || layout.bytes > 2 {
                continue;
            }
            for word in 0..=u16::MAX {
                let before = word.to_le_bytes();
                let texel = decode(format, &before);
                let mut after = [0; 2];
                encode(format, texel, &mut after);
                let is_least = layout.numbers == Numbers::Snorm;
                let is_nan = texel.iter().any(|&own| f32::from_bits(own).is_nan());
                if !is_least && !is_nan {
                    let bytes = layout.bytes as usize;
                    assert_eq!(after[..bytes], before[..bytes], "{format:?} {word:#x}");
                }
            }
        }
    }

    #[test]
    fn known_texels() {
        let mut bytes = [0; 4];
        encode(Format::Bgra8Unorm, floats([1.0, 0.5, 0.0, 1.0]), &mut bytes);
        assert_eq!(bytes, [0, 128, 255, 255]);
        encode(Format::Rgba8Srgb, floats([0.5, 0.0, 1.0, 0.5]), &mut bytes);
        assert_eq!(bytes, [188, 0, 255, 128]);
        encode(
            Format::Rgb9E5Float,
            floats([1.0, 0.5, 2.0, 0.0]),
            &mut bytes,
        );
        assert_eq!(
            decode(Format::Rgb9E5Float, &bytes),
            floats([1.0, 0.5, 2.0, 1.0])
        );
        encode(Format::Rgba8Sint, [200, -200i32 as u32, 5, 0], &mut bytes);
        assert_eq!(bytes, [127, 128, 5, 0]);
        assert_eq!(decode(Format::R8Uint, &[7]), [7, 0, 0, 1]);
    }

    #[test]
    fn a_depth_and_its_stencil_leave_each_other_alone() {
        let mut bytes = [0; 8];
        encode_stencil(Format::D32FloatS8Uint, 0xAB, 0xF0, &mut bytes);
        encode(Format::D32FloatS8Uint, floats([0.25; 4]), &mut bytes);
        assert_eq!(decode_stencil(Format::D32FloatS8Uint, &bytes), 0xA0);
        assert_eq!(decode(Format::D32FloatS8Uint, &bytes)[0], 0.25f32.to_bits());
    }
}
