//! BC6 and BC7: up to three pairs of colours in a block, each kind of block with its own share
//! of bits for colours, partitions and places between them.

use super::{Bits, ONE, as_floats};
use crate::texel::{Texel, small_to_float};

/// Which of two pairs each texel has, a bit each.
const TWO_PARTS: [u16; 64] = [
    0xCCCC, 0x8888, 0xEEEE, 0xECC8, 0xC880, 0xFEEC, 0xFEC8, 0xEC80, 0xC800, 0xFFEC, 0xFE80, 0xE800,
    0xFFE8, 0xFF00, 0xFFF0, 0xF000, 0xF710, 0x008E, 0x7100, 0x08CE, 0x008C, 0x7310, 0x3100, 0x8CCE,
    0x088C, 0x3110, 0x6666, 0x366C, 0x17E8, 0x0FF0, 0x718E, 0x399C, 0xAAAA, 0xF0F0, 0x5A5A, 0x33CC,
    0x3C3C, 0x55AA, 0x9696, 0xA55A, 0x73CE, 0x13C8, 0x324C, 0x3BDC, 0x6996, 0xC33C, 0x9966, 0x0660,
    0x0272, 0x04E4, 0x4E40, 0x2720, 0xC936, 0x936C, 0x39C6, 0x639C, 0x9336, 0x9CC6, 0x817E, 0xE718,
    0xCCF0, 0x0FCC, 0x7744, 0xEE22,
];

/// Which of three pairs, two bits each.
const THREE_PARTS: [u32; 64] = [
    0xAA68_5050,
    0x6A5A_5040,
    0x5A5A_4200,
    0x5450_A0A8,
    0xA5A5_0000,
    0xA0A0_5050,
    0x5555_A0A0,
    0x5A5A_5050,
    0xAA55_0000,
    0xAA55_5500,
    0xAAAA_5500,
    0x9090_9090,
    0x9494_9494,
    0xA4A4_A4A4,
    0xA9A5_9450,
    0x2A0A_4250,
    0xA594_5040,
    0x0A42_5054,
    0xA5A5_A500,
    0x55A0_A0A0,
    0xA8A8_5454,
    0x6A6A_4040,
    0xA4A4_5000,
    0x1A1A_0500,
    0x0050_A4A4,
    0xAAA5_9090,
    0x1469_6914,
    0x6969_1400,
    0xA085_85A0,
    0xAA82_1414,
    0x50A4_A450,
    0x6A5A_0200,
    0xA9A5_8000,
    0x5090_A0A8,
    0xA8A0_9050,
    0x2424_2424,
    0x00AA_5500,
    0x2492_4924,
    0x2449_9224,
    0x50A5_0A50,
    0x500A_A550,
    0xAAAA_4444,
    0x6666_0000,
    0xA5A0_A5A0,
    0x50A0_50A0,
    0x6928_6928,
    0x44AA_AA44,
    0x6666_6600,
    0xAA44_4444,
    0x54A8_54A8,
    0x9580_9580,
    0x9696_9600,
    0xA854_54A8,
    0x8095_9580,
    0xAA14_1414,
    0x9696_0000,
    0xAAAA_1414,
    0xA050_50A0,
    0xA0A5_A5A0,
    0x9600_0000,
    0x4080_4080,
    0xA9A8_A9A8,
    0xAAAA_AA44,
    0x2A4A_5254,
];

/// The texel of the second pair of two whose place has a bit less.
const SECOND_OF_TWO: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];

const SECOND_OF_THREE: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];

const THIRD_OF_THREE: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

/// How far between two ends a place of two, three or four bits is, of 64.
fn weight(place: u32, bits: u32) -> u32 {
    const TWO: [u32; 4] = [0, 21, 43, 64];
    const THREE: [u32; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
    const FOUR: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];
    match bits {
        2 => TWO[place as usize],
        3 => THREE[place as usize],
        _ => FOUR[place as usize],
    }
}

/// How a block is divided into parts.
#[derive(Clone, Copy)]
struct Parts {
    count: u32,
    partition: usize,
}

impl Parts {
    fn of(self, texel: usize) -> usize {
        match self.count {
            1 => 0,
            2 => (TWO_PARTS[self.partition] >> texel & 1) as usize,
            _ => (THREE_PARTS[self.partition] >> (texel * 2) & 3) as usize,
        }
    }

    /// Whether the texel's place has a bit less, because it is known to be zero.
    fn is_anchor(self, texel: usize) -> bool {
        let is = |table: &[u8; 64]| usize::from(table[self.partition]) == texel;
        texel == 0
            || match self.count {
                1 => false,
                2 => is(&SECOND_OF_TWO),
                _ => is(&SECOND_OF_THREE) || is(&THIRD_OF_THREE),
            }
    }

    fn places(self, bits: &mut Bits, width: u32) -> [u32; 16] {
        core::array::from_fn(|texel| bits.take(width - u32::from(self.is_anchor(texel))))
    }
}

/// How a kind of BC7 block shares its bits.
struct Kind {
    parts: u32,
    partition_bits: u32,
    rotation_bits: u32,
    selection_bits: u32,
    colour_bits: u32,
    alpha_bits: u32,
    /// Whether each end, or each pair, has a lowest bit for all its channels.
    has_bit_each: bool,
    has_bit_a_pair: bool,
    place_bits: u32,
    second_place_bits: u32,
}

const fn kind(numbers: [u32; 10]) -> Kind {
    let [
        parts,
        partition_bits,
        rotation_bits,
        selection_bits,
        colour_bits,
        alpha_bits,
        each,
        a_pair,
        place_bits,
        second_place_bits,
    ] = numbers;
    Kind {
        parts,
        partition_bits,
        rotation_bits,
        selection_bits,
        colour_bits,
        alpha_bits,
        has_bit_each: each != 0,
        has_bit_a_pair: a_pair != 0,
        place_bits,
        second_place_bits,
    }
}

const KINDS: [Kind; 8] = [
    kind([3, 4, 0, 0, 4, 0, 1, 0, 3, 0]),
    kind([2, 6, 0, 0, 6, 0, 0, 1, 3, 0]),
    kind([3, 6, 0, 0, 5, 0, 0, 0, 2, 0]),
    kind([2, 6, 0, 0, 7, 0, 1, 0, 2, 0]),
    kind([1, 0, 2, 1, 5, 6, 0, 0, 2, 3]),
    kind([1, 0, 2, 0, 7, 8, 0, 0, 2, 2]),
    kind([1, 0, 0, 0, 7, 7, 1, 0, 4, 0]),
    kind([2, 6, 0, 0, 5, 5, 1, 0, 2, 0]),
];

fn widened(value: u32, bits: u32) -> u32 {
    let high = value << (8 - bits);
    high | high >> bits
}

/// The colours of a BC7 block.
pub(super) fn colours(bytes: &[u8], texels: &mut [Texel]) {
    let number = bytes[0].trailing_zeros() as usize;
    let Some(kind) = KINDS.get(number) else {
        texels.fill([0; 4]);
        return;
    };
    let mut bits = Bits::of(bytes);
    bits.take(number as u32 + 1);
    let parts = Parts {
        count: kind.parts,
        partition: bits.take(kind.partition_bits) as usize,
    };
    let rotation = bits.take(kind.rotation_bits) as usize;
    let selects_other = bits.take(kind.selection_bits) != 0;
    let ends = kind.parts as usize * 2;
    let mut colours = [[0u32; 4]; 6];
    for channel in 0..3 {
        for colour in &mut colours[..ends] {
            colour[channel] = bits.take(kind.colour_bits);
        }
    }
    for colour in &mut colours[..ends] {
        colour[3] = bits.take(kind.alpha_bits);
    }
    let has_lowest = kind.has_bit_each || kind.has_bit_a_pair;
    let mut lowest = [0; 6];
    if kind.has_bit_each {
        for bit in &mut lowest[..ends] {
            *bit = bits.take(1);
        }
    }
    if kind.has_bit_a_pair {
        for pair in lowest[..ends].chunks_exact_mut(2) {
            pair.fill(bits.take(1));
        }
    }
    for (colour, bit) in colours[..ends].iter_mut().zip(lowest) {
        for (channel, value) in colour.iter_mut().enumerate() {
            let own = match channel {
                3 => kind.alpha_bits,
                _ => kind.colour_bits,
            };
            *value = match (own, has_lowest) {
                (0, _) => 255,
                (own, true) => widened(*value << 1 | bit, own + 1),
                (own, false) => widened(*value, own),
            };
        }
    }
    let first = parts.places(&mut bits, kind.place_bits);
    let second = match kind.second_place_bits {
        0 => first,
        width => parts.places(&mut bits, width),
    };
    let second_bits = match kind.second_place_bits {
        0 => kind.place_bits,
        width => width,
    };
    for (place, texel) in texels.iter_mut().enumerate() {
        let pair = parts.of(place) * 2;
        let mut by_colour = weight(first[place], kind.place_bits);
        let mut by_alpha = weight(second[place], second_bits);
        if selects_other {
            core::mem::swap(&mut by_colour, &mut by_alpha);
        }
        let mut own = [0, 1, 2, 3].map(|channel: usize| {
            let weight = if channel == 3 { by_alpha } else { by_colour };
            let [from, to] = [colours[pair][channel], colours[pair + 1][channel]];
            ((from * (64 - weight) + to * weight + 32) >> 6) as u8
        });
        if rotation != 0 {
            own.swap(3, rotation - 1);
        }
        *texel = as_floats(own);
    }
}

/// One of the four ends of a BC6 block.
#[derive(Clone, Copy)]
struct Piece {
    channel: u8,
    end: u8,
    /// The first of its bits, how many there are, and whether the highest comes first.
    first: u8,
    count: u8,
    is_turned: bool,
}

/// How a kind of BC6 block shares its bits.
struct FloatKind {
    parts: u32,
    /// The bits of the first end, and of the others in each channel.
    bits: u32,
    others: [u32; 3],
    /// Whether the others are given by how they differ from the first.
    differs: bool,
    pieces: &'static [Piece],
}

const fn piece(channel: u8, end: u8, first: u8, count: u8) -> Piece {
    Piece {
        channel,
        end,
        first,
        count,
        is_turned: false,
    }
}

const fn turned(channel: u8, first: u8, count: u8) -> Piece {
    Piece {
        channel,
        end: 0,
        first,
        count,
        is_turned: true,
    }
}

const R: u8 = 0;
const G: u8 = 1;
const B: u8 = 2;

#[rustfmt::skip]
const FLOAT_KINDS: [(u32, FloatKind); 14] = [
    (0, FloatKind { parts: 2, bits: 10, others: [5, 5, 5], differs: true, pieces: &[
        piece(G, 2, 4, 1), piece(B, 2, 4, 1), piece(B, 3, 4, 1), piece(R, 0, 0, 10),
        piece(G, 0, 0, 10), piece(B, 0, 0, 10), piece(R, 1, 0, 5), piece(G, 3, 4, 1),
        piece(G, 2, 0, 4), piece(G, 1, 0, 5), piece(B, 3, 0, 1), piece(G, 3, 0, 4),
        piece(B, 1, 0, 5), piece(B, 3, 1, 1), piece(B, 2, 0, 4), piece(R, 2, 0, 5),
        piece(B, 3, 2, 1), piece(R, 3, 0, 5), piece(B, 3, 3, 1),
    ] }),
    (1, FloatKind { parts: 2, bits: 7, others: [6, 6, 6], differs: true, pieces: &[
        piece(G, 2, 5, 1), piece(G, 3, 4, 2), piece(R, 0, 0, 7), piece(B, 3, 0, 2),
        piece(B, 2, 4, 1), piece(G, 0, 0, 7), piece(B, 2, 5, 1), piece(B, 3, 2, 1),
        piece(G, 2, 4, 1), piece(B, 0, 0, 7), piece(B, 3, 3, 1), piece(B, 3, 5, 1),
        piece(B, 3, 4, 1), piece(R, 1, 0, 6), piece(G, 2, 0, 4), piece(G, 1, 0, 6),
        piece(G, 3, 0, 4), piece(B, 1, 0, 6), piece(B, 2, 0, 4), piece(R, 2, 0, 6),
        piece(R, 3, 0, 6),
    ] }),
    (0b00010, FloatKind { parts: 2, bits: 11, others: [5, 4, 4], differs: true, pieces: &[
        piece(R, 0, 0, 10), piece(G, 0, 0, 10), piece(B, 0, 0, 10), piece(R, 1, 0, 5),
        piece(R, 0, 10, 1), piece(G, 2, 0, 4), piece(G, 1, 0, 4), piece(G, 0, 10, 1),
        piece(B, 3, 0, 1), piece(G, 3, 0, 4), piece(B, 1, 0, 4), piece(B, 0, 10, 1),
        piece(B, 3, 1, 1), piece(B, 2, 0, 4), piece(R, 2, 0, 5), piece(B, 3, 2, 1),
        piece(R, 3, 0, 5), piece(B, 3, 3, 1),
    ] }),
    (0b00110, FloatKind { parts: 2, bits: 11, others: [4, 5, 4], differs: true, pieces: &[
        piece(R, 0, 0, 10), piece(G, 0, 0, 10), piece(B, 0, 0, 10), piece(R, 1, 0, 4),
        piece(R, 0, 10, 1), piece(G, 3, 4, 1), piece(G, 2, 0, 4), piece(G, 1, 0, 5),
        piece(G, 0, 10, 1), piece(G, 3, 0, 4), piece(B, 1, 0, 4), piece(B, 0, 10, 1),
        piece(B, 3, 1, 1), piece(B, 2, 0, 4), piece(R, 2, 0, 4), piece(B, 3, 0, 1),
        piece(B, 3, 2, 1), piece(R, 3, 0, 4), piece(G, 2, 4, 1), piece(B, 3, 3, 1),
    ] }),
    (0b01010, FloatKind { parts: 2, bits: 11, others: [4, 4, 5], differs: true, pieces: &[
        piece(R, 0, 0, 10), piece(G, 0, 0, 10), piece(B, 0, 0, 10), piece(R, 1, 0, 4),
        piece(R, 0, 10, 1), piece(B, 2, 4, 1), piece(G, 2, 0, 4), piece(G, 1, 0, 4),
        piece(G, 0, 10, 1), piece(B, 3, 0, 1), piece(G, 3, 0, 4), piece(B, 1, 0, 5),
        piece(B, 0, 10, 1), piece(B, 2, 0, 4), piece(R, 2, 0, 4), piece(B, 3, 1, 1),
        piece(B, 3, 2, 1), piece(R, 3, 0, 4), piece(B, 3, 4, 1), piece(B, 3, 3, 1),
    ] }),
    (0b01110, FloatKind { parts: 2, bits: 9, others: [5, 5, 5], differs: true, pieces: &[
        piece(R, 0, 0, 9), piece(B, 2, 4, 1), piece(G, 0, 0, 9), piece(G, 2, 4, 1),
        piece(B, 0, 0, 9), piece(B, 3, 4, 1), piece(R, 1, 0, 5), piece(G, 3, 4, 1),
        piece(G, 2, 0, 4), piece(G, 1, 0, 5), piece(B, 3, 0, 1), piece(G, 3, 0, 4),
        piece(B, 1, 0, 5), piece(B, 3, 1, 1), piece(B, 2, 0, 4), piece(R, 2, 0, 5),
        piece(B, 3, 2, 1), piece(R, 3, 0, 5), piece(B, 3, 3, 1),
    ] }),
    (0b10010, FloatKind { parts: 2, bits: 8, others: [6, 5, 5], differs: true, pieces: &[
        piece(R, 0, 0, 8), piece(G, 3, 4, 1), piece(B, 2, 4, 1), piece(G, 0, 0, 8),
        piece(B, 3, 2, 1), piece(G, 2, 4, 1), piece(B, 0, 0, 8), piece(B, 3, 3, 2),
        piece(R, 1, 0, 6), piece(G, 2, 0, 4), piece(G, 1, 0, 5), piece(B, 3, 0, 1),
        piece(G, 3, 0, 4), piece(B, 1, 0, 5), piece(B, 3, 1, 1), piece(B, 2, 0, 4),
        piece(R, 2, 0, 6), piece(R, 3, 0, 6),
    ] }),
    (0b10110, FloatKind { parts: 2, bits: 8, others: [5, 6, 5], differs: true, pieces: &[
        piece(R, 0, 0, 8), piece(B, 3, 0, 1), piece(B, 2, 4, 1), piece(G, 0, 0, 8),
        piece(G, 2, 5, 1), piece(G, 2, 4, 1), piece(B, 0, 0, 8), piece(G, 3, 5, 1),
        piece(B, 3, 4, 1), piece(R, 1, 0, 5), piece(G, 3, 4, 1), piece(G, 2, 0, 4),
        piece(G, 1, 0, 6), piece(G, 3, 0, 4), piece(B, 1, 0, 5), piece(B, 3, 1, 1),
        piece(B, 2, 0, 4), piece(R, 2, 0, 5), piece(B, 3, 2, 1), piece(R, 3, 0, 5),
        piece(B, 3, 3, 1),
    ] }),
    (0b11010, FloatKind { parts: 2, bits: 8, others: [5, 5, 6], differs: true, pieces: &[
        piece(R, 0, 0, 8), piece(B, 3, 1, 1), piece(B, 2, 4, 1), piece(G, 0, 0, 8),
        piece(B, 2, 5, 1), piece(G, 2, 4, 1), piece(B, 0, 0, 8), piece(B, 3, 5, 1),
        piece(B, 3, 4, 1), piece(R, 1, 0, 5), piece(G, 3, 4, 1), piece(G, 2, 0, 4),
        piece(G, 1, 0, 5), piece(B, 3, 0, 1), piece(G, 3, 0, 4), piece(B, 1, 0, 6),
        piece(B, 2, 0, 4), piece(R, 2, 0, 5), piece(B, 3, 2, 1), piece(R, 3, 0, 5),
        piece(B, 3, 3, 1),
    ] }),
    (0b11110, FloatKind { parts: 2, bits: 6, others: [6, 6, 6], differs: false, pieces: &[
        piece(R, 0, 0, 6), piece(G, 3, 4, 1), piece(B, 3, 0, 2), piece(B, 2, 4, 1),
        piece(G, 0, 0, 6), piece(G, 2, 5, 1), piece(B, 2, 5, 1), piece(B, 3, 2, 1),
        piece(G, 2, 4, 1), piece(B, 0, 0, 6), piece(G, 3, 5, 1), piece(B, 3, 3, 1),
        piece(B, 3, 5, 1), piece(B, 3, 4, 1), piece(R, 1, 0, 6), piece(G, 2, 0, 4),
        piece(G, 1, 0, 6), piece(G, 3, 0, 4), piece(B, 1, 0, 6), piece(B, 2, 0, 4),
        piece(R, 2, 0, 6), piece(R, 3, 0, 6),
    ] }),
    (0b00011, FloatKind { parts: 1, bits: 10, others: [10, 10, 10], differs: false, pieces: &[
        piece(R, 0, 0, 10), piece(G, 0, 0, 10), piece(B, 0, 0, 10), piece(R, 1, 0, 10),
        piece(G, 1, 0, 10), piece(B, 1, 0, 10),
    ] }),
    (0b00111, FloatKind { parts: 1, bits: 11, others: [9, 9, 9], differs: true, pieces: &[
        piece(R, 0, 0, 10), piece(G, 0, 0, 10), piece(B, 0, 0, 10), piece(R, 1, 0, 9),
        piece(R, 0, 10, 1), piece(G, 1, 0, 9), piece(G, 0, 10, 1), piece(B, 1, 0, 9),
        piece(B, 0, 10, 1),
    ] }),
    (0b01011, FloatKind { parts: 1, bits: 12, others: [8, 8, 8], differs: true, pieces: &[
        piece(R, 0, 0, 10), piece(G, 0, 0, 10), piece(B, 0, 0, 10), piece(R, 1, 0, 8),
        turned(R, 10, 2), piece(G, 1, 0, 8), turned(G, 10, 2), piece(B, 1, 0, 8),
        turned(B, 10, 2),
    ] }),
    (0b01111, FloatKind { parts: 1, bits: 16, others: [4, 4, 4], differs: true, pieces: &[
        piece(R, 0, 0, 10), piece(G, 0, 0, 10), piece(B, 0, 0, 10), piece(R, 1, 0, 4),
        turned(R, 10, 6), piece(G, 1, 0, 4), turned(G, 10, 6), piece(B, 1, 0, 4),
        turned(B, 10, 6),
    ] }),
];

fn signed(value: i32, bits: u32) -> i32 {
    value << (32 - bits) >> (32 - bits)
}

/// An end's number of so many bits, spread over all that a half float's magnitude has.
fn spread(value: i32, bits: u32, is_signed: bool) -> i32 {
    if !is_signed {
        return match value {
            _ if bits >= 15 => value,
            0 => 0,
            value if value == (1 << bits) - 1 => 0xFFFF,
            value => ((value << 15) + 0x4000) >> (bits - 1),
        };
    }
    if bits >= 16 {
        return value;
    }
    let magnitude = match value.abs() {
        0 => 0,
        value if value >= (1 << (bits - 1)) - 1 => 0x7FFF,
        value => ((value << 15) + 0x4000) >> (bits - 1),
    };
    if value < 0 { -magnitude } else { magnitude }
}

/// The half float for a number between two ends.
fn as_half(value: i32, is_signed: bool) -> u32 {
    match is_signed {
        false => (value * 31 >> 6) as u32,
        true if value < 0 => (-value * 31 >> 5) as u32 | 0x8000,
        true => (value * 31 >> 5) as u32,
    }
}

/// The colours of a BC6 block.
pub(super) fn floats(bytes: &[u8], is_signed: bool, texels: &mut [Texel]) {
    let mut bits = Bits::of(bytes);
    let mut number = bits.take(2);
    if number >= 2 {
        number |= bits.take(3) << 2;
    }
    let Some((_, kind)) = FLOAT_KINDS.iter().find(|(own, _)| *own == number) else {
        texels.fill([0, 0, 0, ONE]);
        return;
    };
    let mut ends = [[0i32; 3]; 4];
    for own in kind.pieces {
        let mut value = bits.take(own.count.into());
        if own.is_turned {
            value = value.reverse_bits() >> (32 - u32::from(own.count));
        }
        ends[usize::from(own.end)][usize::from(own.channel)] |= (value as i32) << own.first;
    }
    let count = kind.parts as usize * 2;
    for channel in 0..3 {
        if is_signed {
            ends[0][channel] = signed(ends[0][channel], kind.bits);
        }
        for end in 1..count {
            let mut own = ends[end][channel];
            if kind.differs || is_signed {
                own = signed(own, kind.others[channel]);
            }
            if kind.differs {
                own = (own + ends[0][channel]) & ((1 << kind.bits) - 1);
                if is_signed {
                    own = signed(own, kind.bits);
                }
            }
            ends[end][channel] = own;
        }
    }
    let ends = ends.map(|end| end.map(|value| spread(value, kind.bits, is_signed)));
    let partition_bits = if kind.parts == 2 { 5 } else { 0 };
    let parts = Parts {
        count: kind.parts,
        partition: bits.take(partition_bits) as usize,
    };
    let place_bits = if kind.parts == 2 { 3 } else { 4 };
    let places = parts.places(&mut bits, place_bits);
    for (place, texel) in texels.iter_mut().enumerate() {
        let pair = parts.of(place) * 2;
        let weight = weight(places[place], place_bits) as i32;
        let colour = [0, 1, 2].map(|channel: usize| {
            let [from, to] = [ends[pair][channel], ends[pair + 1][channel]];
            let value = (from * (64 - weight) + to * weight + 32) >> 6;
            small_to_float(as_half(value, is_signed), 16).to_bits()
        });
        *texel = [colour[0], colour[1], colour[2], ONE];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bit_of_a_float_block_has_its_place() {
        for (number, kind) in &FLOAT_KINDS {
            let mode_bits = if *number < 2 { 2 } else { 5 };
            let own: u32 = kind.pieces.iter().map(|own| u32::from(own.count)).sum();
            let expected = if kind.parts == 2 { 77 } else { 65 };
            assert_eq!(mode_bits + own, expected, "kind {number:#b}");
            let mut seen = [[0u32; 3]; 4];
            for own in kind.pieces {
                let bits = ((1 << own.count) - 1) << own.first;
                let end = &mut seen[usize::from(own.end)][usize::from(own.channel)];
                assert_eq!(*end & bits, 0, "kind {number:#b}");
                *end |= bits;
            }
            for channel in 0..3 {
                assert_eq!(seen[0][channel], (1 << kind.bits) - 1);
                for end in &seen[1..kind.parts as usize * 2] {
                    assert_eq!(end[channel], (1 << kind.others[channel]) - 1);
                }
            }
        }
    }

    #[test]
    fn anchors_are_in_their_own_parts() {
        for partition in 0..64 {
            let two = Parts {
                count: 2,
                partition,
            };
            assert_eq!(two.of(0), 0);
            assert_eq!(two.of(SECOND_OF_TWO[partition].into()), 1);
            let three = Parts {
                count: 3,
                partition,
            };
            assert_eq!(three.of(0), 0);
            assert_eq!(three.of(SECOND_OF_THREE[partition].into()), 1);
            assert_eq!(three.of(THIRD_OF_THREE[partition].into()), 2);
        }
    }

    #[test]
    fn a_block_of_one_pair_goes_from_one_colour_to_the_other() {
        let mut whole = 0u128;
        let mut at = 0;
        let mut put = |value: u128, bits: u32| {
            whole |= value << at;
            at += bits;
        };
        put(1 << 6, 7);
        for end in [[0, 127], [127, 0], [64, 64], [127, 127]]
            .into_iter()
            .flatten()
        {
            put(end, 7);
        }
        put(1, 1);
        put(1, 1);
        put(0, 3);
        put(15, 4);
        put(8, 4);
        let mut texels = [[0; 4]; 16];
        colours(&whole.to_le_bytes(), &mut texels);
        let own = |place: usize| {
            texels[place].map(|channel| (f32::from_bits(channel) * 255.0 + 0.5) as u8)
        };
        assert_eq!(own(0), [1, 255, 129, 255]);
        assert_eq!(own(1), [255, 1, 129, 255]);
        assert_eq!(own(2), [136, 120, 129, 255]);
    }

    #[test]
    fn an_even_float_block() {
        let one_half = 0x3C00u32;
        let end = one_half * 64 / 31 + 1;
        let mut whole = 0b01111u128;
        let mut at = 5;
        for _ in 0..3 {
            whole |= u128::from(end & 0x3FF) << at;
            at += 10;
        }
        let high = (end >> 10).reverse_bits() >> 26;
        for _ in 0..3 {
            at += 4;
            whole |= u128::from(high) << at;
            at += 6;
        }
        let mut texels = [[0; 4]; 16];
        floats(&whole.to_le_bytes(), false, &mut texels);
        for texel in texels {
            assert!((f32::from_bits(texel[0]) - 1.0).abs() < 2e-3);
            assert_eq!(texel[3], ONE);
        }
    }
}
