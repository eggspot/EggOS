//! ETC1, ETC2 and EAC: a colour for each half of a block and how much brighter or darker each
//! texel is, or colours laid out in other ways where that would overflow.

use super::as_floats;
use crate::texel::Texel;

const SHADES: [[i32; 2]; 8] = [
    [2, 8],
    [5, 17],
    [9, 29],
    [13, 42],
    [18, 60],
    [24, 80],
    [33, 106],
    [47, 183],
];

const DISTANCES: [i32; 8] = [3, 6, 11, 16, 23, 32, 41, 64];

const ALPHA_SHADES: [[i32; 4]; 16] = [
    [-3, -6, -9, -15],
    [-3, -7, -10, -13],
    [-2, -5, -8, -13],
    [-2, -4, -6, -13],
    [-3, -6, -8, -12],
    [-3, -7, -9, -11],
    [-4, -7, -8, -11],
    [-3, -5, -8, -11],
    [-2, -6, -8, -10],
    [-2, -5, -8, -10],
    [-2, -4, -8, -10],
    [-2, -5, -7, -10],
    [-3, -4, -7, -10],
    [-1, -2, -3, -10],
    [-4, -6, -8, -9],
    [-3, -5, -7, -9],
];

fn bits(block: u64, high: u32, low: u32) -> i32 {
    (block >> low & ((1 << (high - low + 1)) - 1)) as i32
}

fn signed_three(value: i32) -> i32 {
    value << 29 >> 29
}

fn five_to_eight(value: i32) -> i32 {
    value << 3 | value >> 2
}

fn four_to_eight(value: i32) -> i32 {
    value << 4 | value
}

fn six_to_eight(value: i32) -> i32 {
    value << 2 | value >> 4
}

fn seven_to_eight(value: i32) -> i32 {
    value << 1 | value >> 6
}

fn limited(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// The two bits that say which of its colours a texel takes; texels go down first.
fn choice(block: u64, across: usize, down: usize) -> usize {
    let place = across * 4 + down;
    ((block >> (place + 16) & 1) << 1 | block >> place & 1) as usize
}

fn set(texels: &mut [Texel], block: u64, palette: &[[i32; 3]; 4], is_open: bool) {
    for down in 0..4 {
        for across in 0..4 {
            let own = choice(block, across, down);
            let texel = &mut texels[down * 4 + across];
            *texel = if is_open && own == 2 {
                [0; 4]
            } else {
                let [red, green, blue] = palette[own].map(limited);
                as_floats([red, green, blue, 255])
            };
        }
    }
}

/// The colours of a block. Where it is `punched`, a bit says whether some texels are wholly
/// transparent.
pub(super) fn colours(bytes: &[u8], punched: bool, texels: &mut [Texel]) {
    let mut whole = [0; 8];
    whole.copy_from_slice(&bytes[..8]);
    let block = u64::from_be_bytes(whole);
    let flag = bits(block, 33, 33) != 0;
    let is_open = punched && !flag;
    if !punched && !flag {
        let parts = [60, 52, 44].map(|first| {
            [
                four_to_eight(bits(block, first + 3, first)),
                four_to_eight(bits(block, first - 1, first - 4)),
            ]
        });
        halves(block, parts, false, texels);
        return;
    }
    let bases = [59, 51, 43].map(|first| bits(block, first + 4, first));
    let steps = [56, 48, 40].map(|first| signed_three(bits(block, first + 2, first)));
    let others = [0, 1, 2].map(|channel: usize| bases[channel] + steps[channel]);
    let overflows = others.map(|other| !(0..32).contains(&other));
    match overflows {
        [true, ..] => with_one_apart(block, is_open, texels),
        [_, true, _] => with_two_pairs(block, is_open, texels),
        [_, _, true] => plane(block, texels),
        _ => {
            let parts = [0, 1, 2].map(|channel: usize| {
                [
                    five_to_eight(bases[channel]),
                    five_to_eight(others[channel]),
                ]
            });
            halves(block, parts, is_open, texels);
        }
    }
}

/// Two halves beside or below each other, each with a colour and its shades.
fn halves(block: u64, parts: [[i32; 2]; 3], is_open: bool, texels: &mut [Texel]) {
    let is_stacked = bits(block, 32, 32) != 0;
    let tables = [bits(block, 39, 37), bits(block, 36, 34)];
    for down in 0..4 {
        for across in 0..4 {
            let half = if is_stacked { down / 2 } else { across / 2 };
            let own = choice(block, across, down);
            let texel = &mut texels[down * 4 + across];
            if is_open && own == 2 {
                *texel = [0; 4];
                continue;
            }
            let shades = SHADES[tables[half] as usize];
            let shade = match (own, is_open) {
                (0, true) => 0,
                (0, false) => shades[0],
                (1, _) => shades[1],
                (2, _) => -shades[0],
                _ => -shades[1],
            };
            let [red, green, blue] = parts.map(|channel| limited(channel[half] + shade));
            *texel = as_floats([red, green, blue, 255]);
        }
    }
}

fn moved(colour: [i32; 3], by: i32) -> [i32; 3] {
    colour.map(|channel| channel + by)
}

/// One colour alone and another with two on either side of it.
fn with_one_apart(block: u64, is_open: bool, texels: &mut [Texel]) {
    let red = bits(block, 60, 59) << 2 | bits(block, 57, 56);
    let alone = [red, bits(block, 55, 52), bits(block, 51, 48)].map(four_to_eight);
    let middle = [47, 43, 39].map(|high| four_to_eight(bits(block, high, high - 3)));
    let distance = DISTANCES[(bits(block, 35, 34) << 1 | bits(block, 32, 32)) as usize];
    let palette = [
        alone,
        moved(middle, distance),
        middle,
        moved(middle, -distance),
    ];
    set(texels, block, &palette, is_open);
}

/// Two colours with one on either side of each.
fn with_two_pairs(block: u64, is_open: bool, texels: &mut [Texel]) {
    let first = [
        bits(block, 62, 59),
        bits(block, 58, 56) << 1 | bits(block, 52, 52),
        bits(block, 51, 51) << 3 | bits(block, 49, 47),
    ];
    let second = [
        bits(block, 46, 43),
        bits(block, 42, 39),
        bits(block, 38, 35),
    ];
    let whole = |colour: [i32; 3]| colour[0] << 8 | colour[1] << 4 | colour[2];
    let is_not_less = whole(first) >= whole(second);
    let table = bits(block, 34, 34) << 2 | bits(block, 32, 32) << 1 | i32::from(is_not_less);
    let distance = DISTANCES[table as usize];
    let [first, second] = [first, second].map(|colour| colour.map(four_to_eight));
    let palette = [
        moved(first, distance),
        moved(first, -distance),
        moved(second, distance),
        moved(second, -distance),
    ];
    set(texels, block, &palette, is_open);
}

/// Three corners and a plane through them.
fn plane(block: u64, texels: &mut [Texel]) {
    let origin = [
        six_to_eight(bits(block, 62, 57)),
        seven_to_eight(bits(block, 56, 56) << 6 | bits(block, 54, 49)),
        six_to_eight(bits(block, 48, 48) << 5 | bits(block, 44, 43) << 3 | bits(block, 41, 39)),
    ];
    let right = [
        six_to_eight(bits(block, 38, 34) << 1 | bits(block, 32, 32)),
        seven_to_eight(bits(block, 31, 25)),
        six_to_eight(bits(block, 24, 19)),
    ];
    let below = [
        six_to_eight(bits(block, 18, 13)),
        seven_to_eight(bits(block, 12, 6)),
        six_to_eight(bits(block, 5, 0)),
    ];
    for down in 0..4 {
        for across in 0..4 {
            let [red, green, blue] = [0, 1, 2].map(|channel: usize| {
                let own = origin[channel];
                let sum = across * (right[channel] - own) + down * (below[channel] - own);
                limited((sum + 4 * own + 2) >> 2)
            });
            texels[(down * 4 + across) as usize] = as_floats([red, green, blue, 255]);
        }
    }
}

/// The shade a texel of an EAC block has.
fn alpha_shade(block: u64, place: usize) -> i32 {
    let (across, down) = (place % 4, place / 4);
    let first = 45 - (across * 4 + down) as u32 * 3;
    let own = bits(block, first + 2, first) as usize;
    let shade = ALPHA_SHADES[bits(block, 51, 48) as usize][own % 4];
    if own < 4 { shade } else { -shade - 1 }
}

pub(super) fn alphas(bytes: &[u8], texels: &mut [Texel]) {
    let mut whole = [0; 8];
    whole.copy_from_slice(&bytes[..8]);
    let block = u64::from_be_bytes(whole);
    let base = bits(block, 63, 56);
    let times = bits(block, 55, 52);
    for (place, texel) in texels.iter_mut().enumerate() {
        let alpha = limited(base + alpha_shade(block, place) * times);
        texel[3] = (f32::from(alpha) / 255.0).to_bits();
    }
}

/// One channel of eleven bits.
pub(super) fn channel(bytes: &[u8], is_signed: bool, texels: &mut [Texel], channel: usize) {
    let mut whole = [0; 8];
    whole.copy_from_slice(&bytes[..8]);
    let block = u64::from_be_bytes(whole);
    let times = match bits(block, 55, 52) {
        0 => 1,
        times => times * 8,
    };
    for (place, texel) in texels.iter_mut().enumerate() {
        let shade = alpha_shade(block, place) * times;
        let value = if is_signed {
            let base = i32::from(bytes[0] as i8).max(-127) * 8;
            (base + shade).clamp(-1023, 1023) as f32 / 1023.0
        } else {
            let base = i32::from(bytes[0]) * 8 + 4;
            (base + shade).clamp(0, 2047) as f32 / 2047.0
        };
        texel[channel] = value.to_bits();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_even_block_has_its_colour_and_its_shade() {
        let mut texels = [[0; 4]; 16];
        colours(&[0x88, 0x44, 0xCC, 0x00, 0, 0, 0, 0], false, &mut texels);
        let expected = as_floats([0x88 + 2, 0x44 + 2, 0xCC + 2, 255]);
        assert!(texels.iter().all(|&texel| texel == expected));
    }

    #[test]
    fn a_plane_rises_from_one_corner_to_another() {
        let mut texels = [[0; 4]; 16];
        let block = 1u64 << 33 | 0b100 << 40 | 0b11111 << 34 | 1 << 32;
        colours(&block.to_be_bytes(), false, &mut texels);
        let reds = [0, 1, 2, 3, 12]
            .map(|place: usize| (f32::from_bits(texels[place][0]) * 255.0 + 0.5) as u8);
        assert_eq!(reds, [0, 64, 128, 191, 0]);
    }

    #[test]
    fn an_alpha_block_without_shades_is_even() {
        let mut texels = [[0; 4]; 16];
        alphas(&[100, 0x0D, 0, 0, 0, 0, 0, 0], &mut texels);
        let expected = (100f32 / 255.0).to_bits();
        assert!(texels.iter().all(|texel| texel[3] == expected));
        channel(&[0, 0x0D, 0, 0, 0, 0, 0, 0], false, &mut texels, 0);
        assert_eq!(f32::from_bits(texels[0][0]), 3.0 / 2047.0);
    }
}
