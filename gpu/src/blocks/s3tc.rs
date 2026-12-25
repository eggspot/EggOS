//! BC1 to BC5: two colours, or two numbers, and for each texel how far it is between them.

use super::as_floats;
use crate::texel::Texel;

fn widen(colour: u16) -> [u16; 3] {
    let [red, green, blue] = [colour >> 11, colour >> 5 & 0x3F, colour & 0x1F];
    [
        red << 3 | red >> 2,
        green << 2 | green >> 4,
        blue << 3 | blue >> 2,
    ]
}

/// The colours of BC1 to BC3. `has_alpha` is only there for BC1, whose blocks can have three
/// colours and black.
pub(super) fn colours(bytes: &[u8], has_alpha: Option<bool>, texels: &mut [Texel]) {
    let ends = [0, 2].map(|at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]));
    let [first, second] = ends.map(widen);
    let mix = |a: u16, b: u16| {
        [0, 1, 2].map(|channel: usize| ((first[channel] * a + second[channel] * b) / (a + b)) as u8)
    };
    let with_alpha = |colour: [u8; 3], alpha: u8| [colour[0], colour[1], colour[2], alpha];
    let palette = if has_alpha.is_none() || ends[0] > ends[1] {
        [mix(1, 0), mix(0, 1), mix(2, 1), mix(1, 2)].map(|colour| with_alpha(colour, 255))
    } else {
        let black = if has_alpha == Some(true) { 0 } else { 255 };
        [
            with_alpha(mix(1, 0), 255),
            with_alpha(mix(0, 1), 255),
            with_alpha(mix(1, 1), 255),
            [0, 0, 0, black],
        ]
    };
    let choices = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    for (place, texel) in texels.iter_mut().enumerate() {
        *texel = as_floats(palette[(choices >> (place * 2) & 3) as usize]);
    }
}

/// BC2's alphas of four bits each.
pub(super) fn even_alphas(bytes: &[u8], texels: &mut [Texel]) {
    for (place, texel) in texels.iter_mut().enumerate() {
        let alpha = bytes[place / 2] >> (place % 2 * 4) & 0xF;
        texel[3] = (f32::from(alpha) / 15.0).to_bits();
    }
}

/// One channel as BC3's alpha, BC4 and BC5 have it.
pub(super) fn channel(bytes: &[u8], is_signed: bool, texels: &mut [Texel], channel: usize) {
    let [first, second] = [bytes[0], bytes[1]].map(|end| match is_signed {
        true => f32::from(end as i8).max(-127.0) / 127.0,
        false => f32::from(end) / 255.0,
    });
    let is_long = match is_signed {
        true => bytes[0] as i8 > bytes[1] as i8,
        false => bytes[0] > bytes[1],
    };
    let least = if is_signed { -1.0 } else { 0.0 };
    let mix = |step: u32, steps: u32| {
        (first * (steps - step) as f32 + second * step as f32) / steps as f32
    };
    let mut palette = [first, second, 0.0, 0.0, 0.0, 0.0, least, 1.0];
    let steps = if is_long { 7 } else { 5 };
    for step in 1..steps {
        palette[step as usize + 1] = mix(step, steps);
    }
    let mut whole = [0; 8];
    whole[..6].copy_from_slice(&bytes[2..8]);
    let choices = u64::from_le_bytes(whole);
    for (place, texel) in texels.iter_mut().enumerate() {
        texel[channel] = palette[(choices >> (place * 3) & 7) as usize].to_bits();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes_of(texel: Texel) -> [u8; 4] {
        texel.map(|channel| (f32::from_bits(channel) * 255.0 + 0.5) as u8)
    }

    #[test]
    fn a_block_with_four_colours_and_one_with_three() {
        let mut texels = [[0; 4]; 16];
        colours(
            &[0x00, 0xF8, 0x1F, 0x00, 0xE4, 0, 0, 0],
            Some(true),
            &mut texels,
        );
        let row = [0, 1, 2, 3].map(|place: usize| bytes_of(texels[place]));
        assert_eq!(
            row,
            [
                [255, 0, 0, 255],
                [0, 0, 255, 255],
                [170, 0, 85, 255],
                [85, 0, 170, 255]
            ]
        );
        colours(
            &[0x1F, 0x00, 0x00, 0xF8, 0xE4, 0, 0, 0],
            Some(true),
            &mut texels,
        );
        assert_eq!(bytes_of(texels[2]), [127, 0, 127, 255]);
        assert_eq!(texels[3], [0; 4]);
        colours(
            &[0x1F, 0x00, 0x00, 0xF8, 0xE4, 0, 0, 0],
            Some(false),
            &mut texels,
        );
        assert_eq!(bytes_of(texels[3]), [0, 0, 0, 255]);
    }

    #[test]
    fn numbers_between_two_ends() {
        let mut texels = [[0; 4]; 16];
        let choices = 0o76_543_210u32.to_le_bytes();
        let block = [255, 0, choices[0], choices[1], choices[2], 0, 0, 0];
        channel(&block, false, &mut texels, 0);
        let own = [0, 1, 2, 7].map(|place: usize| f32::from_bits(texels[place][0]));
        assert_eq!(own, [1.0, 0.0, 6.0 / 7.0, 1.0 / 7.0]);
        let block = [0x81, 0x7F, choices[0], choices[1], choices[2], 0, 0, 0];
        channel(&block, true, &mut texels, 0);
        let own = [0, 1, 6, 7].map(|place: usize| f32::from_bits(texels[place][0]));
        assert_eq!(own, [-1.0, 1.0, -1.0, 1.0]);
    }
}
