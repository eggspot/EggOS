//! ASTC: a grid of weights for the block, up to four pairs of colours, and both written in
//! numbers of whichever range makes the most of the bits there are.

use super::ONE;
use crate::texel::{MOST_IN_BLOCK, Texel, small_to_float};

/// What a block that means nothing looks like.
const WRONG: Texel = [ONE, 0, ONE, ONE];
const VOID: u128 = 0x1FC;
const MOST_WEIGHTS: usize = 64;
const MOST_NUMBERS: usize = 18;

/// How a sequence of numbers is packed: some bits each, and a trit or a quint shared among
/// several.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Range {
    bits: u32,
    trits: bool,
    quints: bool,
}

const fn range(bits: u32, more: u32) -> Range {
    Range {
        bits,
        trits: more == 3,
        quints: more == 5,
    }
}

const WEIGHT_RANGES: [Range; 12] = [
    range(1, 0),
    range(0, 3),
    range(2, 0),
    range(0, 5),
    range(1, 3),
    range(3, 0),
    range(1, 5),
    range(2, 3),
    range(4, 0),
    range(2, 5),
    range(3, 3),
    range(5, 0),
];

/// From the widest to the narrowest.
const COLOUR_RANGES: [Range; 17] = [
    range(8, 0),
    range(6, 3),
    range(5, 5),
    range(7, 0),
    range(5, 3),
    range(4, 5),
    range(6, 0),
    range(4, 3),
    range(3, 5),
    range(5, 0),
    range(3, 3),
    range(2, 5),
    range(4, 0),
    range(2, 3),
    range(1, 5),
    range(3, 0),
    range(1, 3),
];

/// A packed number: its own bits, and its trit or quint.
#[derive(Clone, Copy, Default)]
struct Packed {
    bits: u32,
    more: u32,
}

fn at(whole: u128, first: u32, count: u32) -> u32 {
    (whole >> first) as u32 & ((1 << count) - 1)
}

fn bit(word: u32, place: u32) -> u32 {
    word >> place & 1
}

fn trits(word: u32) -> [u32; 5] {
    let (rest, last, fourth) = if word >> 2 & 7 == 7 {
        (word >> 5 << 2 | word & 3, 2, 2)
    } else if word >> 5 & 3 == 3 {
        (word & 0x1F, 2, bit(word, 7))
    } else {
        (word & 0x1F, bit(word, 7), word >> 5 & 3)
    };
    let [first, second, third] = if rest & 3 == 3 {
        let low = bit(rest, 3) << 1 | bit(rest, 2) & !bit(rest, 3);
        [low, bit(rest, 4), 2]
    } else if rest >> 2 & 3 == 3 {
        [rest & 3, 2, 2]
    } else {
        let low = bit(rest, 1) << 1 | bit(rest, 0) & !bit(rest, 1);
        [low, rest >> 2 & 3, bit(rest, 4)]
    };
    [first, second, third, fourth, last]
}

fn quints(word: u32) -> [u32; 3] {
    if word >> 1 & 3 == 3 && word >> 5 & 3 == 0 {
        let open = !bit(word, 0) & 1;
        let third = bit(word, 0) << 2 | (bit(word, 4) & open) << 1 | bit(word, 3) & open;
        return [4, 4, third];
    }
    let (rest, third) = if word >> 1 & 3 == 3 {
        (
            (word >> 3 & 3) << 3 | (!(word >> 5) & 3) << 1 | bit(word, 0),
            4,
        )
    } else {
        (word & 0x1F, word >> 5 & 3)
    };
    match rest & 7 {
        5 => [rest >> 3, 4, third],
        low => [low, rest >> 3, third],
    }
}

impl Range {
    /// The bits that `count` numbers take.
    const fn size(self, count: u32) -> u32 {
        let own = count * self.bits;
        if self.trits {
            own + (count * 8).div_ceil(5)
        } else if self.quints {
            own + (count * 7).div_ceil(3)
        } else {
            own
        }
    }

    /// Takes `numbers` out of `whole` from bit `first` on.
    fn unpack(self, whole: u128, first: u32, numbers: &mut [Packed]) {
        /// How many bits of the shared part follow each number.
        const AFTER_TRITS: [u32; 5] = [2, 2, 1, 2, 1];
        const AFTER_QUINTS: [u32; 3] = [3, 2, 2];
        let after: &[u32] = match (self.trits, self.quints) {
            (true, _) => &AFTER_TRITS,
            (_, true) => &AFTER_QUINTS,
            _ => &[0],
        };
        let end = first + self.size(numbers.len() as u32);
        let mut place = first;
        let mut take = |count: u32| {
            let there = count.min(end.saturating_sub(place));
            let own = at(whole, place.min(127), there);
            place += count;
            own
        };
        for group in numbers.chunks_mut(after.len()) {
            let mut shared = 0;
            let mut known = 0;
            for (number, &bits) in after.iter().enumerate() {
                let own = take(if number < group.len() { self.bits } else { 0 });
                if let Some(number) = group.get_mut(number) {
                    number.bits = own;
                }
                shared |= take(bits) << known;
                known += bits;
            }
            if self.trits {
                for (number, more) in group.iter_mut().zip(trits(shared)) {
                    number.more = more;
                }
            } else if self.quints {
                for (number, more) in group.iter_mut().zip(quints(shared)) {
                    number.more = more;
                }
            }
        }
    }

    /// The number between 0 and 255 that a packed one of a colour stands for.
    fn colour(self, number: Packed) -> u32 {
        let own = number.bits;
        if !self.trits && !self.quints {
            let mut value = 0;
            let mut place = 8;
            while place > 0 {
                let next = place as i32 - self.bits as i32;
                value |= if next >= 0 { own << next } else { own >> -next };
                place = place.saturating_sub(self.bits);
            }
            return value & 0xFF;
        }
        let low = if own & 1 != 0 { 0x1FF } else { 0 };
        let rest = own >> 1;
        let (times, more) = match (self.trits, self.bits) {
            (true, 1) => (204, 0),
            (true, 2) => (93, rest * 0b1_0001_0110),
            (true, 3) => (44, rest * 0b1000_0101),
            (true, 4) => (22, rest * 0b100_0001),
            (true, 5) => (11, rest << 5 | rest >> 2),
            (true, _) => (5, rest << 4 | rest >> 4),
            (_, 1) => (113, 0),
            (_, 2) => (54, rest * 0b1_0000_1100),
            (_, 3) => (26, rest << 7 | rest << 1 | rest >> 1),
            (_, 4) => (13, rest << 6 | rest >> 1),
            _ => (6, rest << 5 | rest >> 3),
        };
        let value = (number.more * times + more) ^ low;
        low & 0x80 | value >> 2
    }

    /// The weight between 0 and 64 that a packed one stands for.
    fn weight(self, number: Packed) -> u32 {
        let own = number.bits;
        let value = match (self.trits, self.quints, self.bits) {
            (true, _, 0) => [0, 32, 63][number.more as usize],
            (_, true, 0) => [0, 16, 32, 47, 63][number.more as usize],
            (false, false, bits) => match bits {
                1 => own * 63,
                2 => own * 0b01_0101,
                3 => own * 0b00_1001,
                4 => own << 2 | own >> 2,
                _ => own << 1 | own >> 4,
            },
            (is_trit, _, bits) => {
                let low = if own & 1 != 0 { 0x7F } else { 0 };
                let rest = own >> 1;
                let (times, more) = match (is_trit, bits) {
                    (true, 1) => (50, 0),
                    (true, 2) => (23, rest * 0b100_0101),
                    (true, _) => (11, rest * 0b10_0001),
                    (false, 1) => (28, 0),
                    (false, _) => (13, rest * 0b100_0010),
                };
                let value = (number.more * times + more) ^ low;
                low & 0x20 | value >> 2
            }
        };
        value + u32::from(value > 32)
    }
}

/// The size of the grid of weights, how they are packed, and whether there are two planes.
struct Grid {
    width: u32,
    height: u32,
    range: Range,
    has_two_planes: bool,
}

impl Grid {
    fn of(mode: u32) -> Option<Self> {
        let a = mode >> 5 & 3;
        let b = mode >> 7 & 3;
        let mut is_wide = bit(mode, 9);
        let mut has_two_planes = bit(mode, 10) != 0;
        let (own_range, width, height) = if mode & 3 != 0 {
            let (width, height) = match mode >> 2 & 3 {
                0 => (b + 4, a + 2),
                1 => (b + 8, a + 2),
                2 => (a + 2, b + 8),
                _ if b & 2 == 0 => (a + 2, (b & 1) + 6),
                _ => ((b & 1) + 2, a + 2),
            };
            ((mode & 3) << 1 | bit(mode, 4), width, height)
        } else {
            let (width, height) = match (b, a) {
                (0, _) => (12, a + 2),
                (1, _) => (a + 2, 12),
                (2, _) => {
                    is_wide = 0;
                    has_two_planes = false;
                    (a + 6, (mode >> 9 & 3) + 6)
                }
                (_, 0) => (6, 10),
                (_, 1) => (10, 6),
                _ => return None,
            };
            ((mode >> 2 & 3) << 1 | bit(mode, 4), width, height)
        };
        let place = own_range.checked_sub(2)? + is_wide * 6;
        Some(Self {
            width,
            height,
            range: WEIGHT_RANGES[place as usize],
            has_two_planes,
        })
    }

    const fn weights(&self) -> u32 {
        self.width * self.height * if self.has_two_planes { 2 } else { 1 }
    }
}

/// A pair of colours, and which of their channels are of the high range: twelve bits that stand
/// for a logarithm.
#[derive(Clone, Copy, Default)]
struct Ends {
    ends: [[i32; 4]; 2],
    is_high: bool,
    is_alpha_high: bool,
}

fn blue_contract([red, green, blue, alpha]: [i32; 4]) -> [i32; 4] {
    [(red + blue) >> 1, (green + blue) >> 1, blue, alpha]
}

/// Moves a bit from an offset to its base and gives the offset its sign.
fn transfer(offset: i32, base: i32) -> (i32, i32) {
    let base = base >> 1 | offset & 0x80;
    let offset = offset >> 1 & 0x3F;
    let offset = if offset & 0x20 != 0 {
        offset - 0x40
    } else {
        offset
    };
    (offset, base)
}

const HIGH_ONE: i32 = 0x780;

impl Ends {
    fn low(ends: [[i32; 4]; 2]) -> Self {
        Self {
            ends: ends.map(|end| end.map(|channel| channel.clamp(0, 255))),
            is_high: false,
            is_alpha_high: false,
        }
    }

    fn high(ends: [[i32; 3]; 2]) -> Self {
        Self {
            ends: ends.map(|end| {
                let [red, green, blue] = end.map(|channel| channel.clamp(0, 0xFFF));
                [red, green, blue, HIGH_ONE]
            }),
            is_high: true,
            is_alpha_high: true,
        }
    }

    /// The pair that the numbers `v` stand for in `mode`.
    fn of(mode: u32, v: &[i32]) -> Self {
        let grey = |light: i32, alpha: i32| [light, light, light, alpha];
        match mode {
            0 => Self::low([grey(v[0], 255), grey(v[1], 255)]),
            1 => {
                let first = v[0] >> 2 | v[1] & 0xC0;
                let second = (first + (v[1] & 0x3F)).min(255);
                Self::low([grey(first, 255), grey(second, 255)])
            }
            2 => {
                let [first, second] = match v[1] >= v[0] {
                    true => [v[0] << 4, v[1] << 4],
                    false => [(v[1] << 4) + 8, (v[0] << 4) - 8],
                };
                Self::high([[first; 3], [second; 3]])
            }
            3 => {
                let (first, by) = match v[0] & 0x80 {
                    0 => ((v[1] & 0xF0) << 4 | (v[0] & 0x7F) << 1, (v[1] & 0x0F) << 1),
                    _ => ((v[1] & 0xE0) << 4 | (v[0] & 0x7F) << 2, (v[1] & 0x1F) << 2),
                };
                Self::high([[first; 3], [first + by; 3]])
            }
            4 => Self::low([grey(v[0], v[2]), grey(v[1], v[3])]),
            5 => {
                let (light_by, light) = transfer(v[1], v[0]);
                let (alpha_by, alpha) = transfer(v[3], v[2]);
                Self::low([grey(light, alpha), grey(light + light_by, alpha + alpha_by)])
            }
            6 => {
                let scaled = [0, 1, 2].map(|channel: usize| v[channel] * v[3] >> 8);
                Self::low([
                    [scaled[0], scaled[1], scaled[2], 255],
                    [v[0], v[1], v[2], 255],
                ])
            }
            7 => high_scaled(v),
            8 => ordered([[v[0], v[2], v[4], 255], [v[1], v[3], v[5], 255]]),
            9 => based(v, [255, 0]),
            10 => {
                let scaled = [0, 1, 2].map(|channel: usize| v[channel] * v[3] >> 8);
                Self::low([
                    [scaled[0], scaled[1], scaled[2], v[4]],
                    [v[0], v[1], v[2], v[5]],
                ])
            }
            11 => high_colours(v),
            12 => ordered([[v[0], v[2], v[4], v[6]], [v[1], v[3], v[5], v[7]]]),
            13 => {
                let (by, alpha) = transfer(v[7], v[6]);
                based(v, [alpha, by])
            }
            14 => {
                let mut own = high_colours(v);
                own.ends[0][3] = v[6];
                own.ends[1][3] = v[7];
                own.is_alpha_high = false;
                own
            }
            _ => {
                let mut own = high_colours(v);
                let [first, second] = high_alphas(v[6], v[7]);
                own.ends[0][3] = first;
                own.ends[1][3] = second;
                own
            }
        }
    }
}

/// Two colours, or the other way round and with less blue where the first is the brighter.
fn ordered([first, second]: [[i32; 4]; 2]) -> Ends {
    let light = |colour: [i32; 4]| colour[0] + colour[1] + colour[2];
    match light(second) >= light(first) {
        true => Ends::low([first, second]),
        false => Ends::low([blue_contract(second), blue_contract(first)]),
    }
}

/// A colour and what is added to it for the second.
fn based(v: &[i32], [alpha, alpha_by]: [i32; 2]) -> Ends {
    let pairs = [0, 2, 4].map(|first: usize| transfer(v[first + 1], v[first]));
    let first = [pairs[0].1, pairs[1].1, pairs[2].1, alpha];
    let by = [pairs[0].0, pairs[1].0, pairs[2].0, alpha_by];
    let second = [0, 1, 2, 3].map(|channel: usize| first[channel] + by[channel]);
    match by[0] + by[1] + by[2] >= 0 {
        true => Ends::low([first, second]),
        false => Ends::low([blue_contract(second), blue_contract(first)]),
    }
}

/// Puts bit `from` of `word` at bit `to` where the kind of block is one of `kinds`.
fn scattered(kind: u32, places: &[(u32, i32, u32)]) -> i32 {
    places
        .iter()
        .filter(|(kinds, ..)| kinds >> kind & 1 != 0)
        .map(|&(_, bit, to)| bit << to)
        .sum()
}

fn one_bit(word: i32, place: u32) -> i32 {
    word >> place & 1
}

/// Swaps red with the channel that is the largest.
fn with_major(mut colour: [i32; 3], major: i32) -> [i32; 3] {
    colour.swap(0, major as usize % 3);
    colour
}

/// A bright colour and how much darker the other is.
fn high_scaled(v: &[i32]) -> Ends {
    const SHIFTS: [u32; 6] = [1, 1, 2, 3, 4, 5];
    let choice = (v[0] & 0xC0) >> 6 | (v[1] & 0x80) >> 5 | (v[2] & 0x80) >> 4;
    let (major, kind) = match choice {
        0xF => (0, 5),
        _ if choice & 0xC != 0xC => (choice >> 2, choice as u32 & 3),
        _ => (choice & 3, 4),
    };
    let x = [
        one_bit(v[1], 6),
        one_bit(v[1], 5),
        one_bit(v[2], 6),
        one_bit(v[2], 5),
        one_bit(v[3], 7),
        one_bit(v[3], 6),
        one_bit(v[3], 5),
    ];
    let red = v[0] & 0x3F
        | scattered(
            kind,
            &[
                (0x3B, x[4], 6),
                (0x04, x[3], 6),
                (0x10, x[5], 7),
                (0x0F, x[2], 7),
                (0x05, x[1], 8),
                (0x0A, x[0], 8),
                (0x05, x[0], 9),
                (0x02, x[6], 9),
                (0x01, x[3], 10),
                (0x02, x[5], 10),
            ],
        );
    let green = v[1] & 0x1F | scattered(kind, &[(0x30, x[0], 6), (0x3A, x[1], 5)]);
    let blue = v[2] & 0x1F | scattered(kind, &[(0x30, x[2], 6), (0x3A, x[3], 5)]);
    let by = v[3] & 0x1F | scattered(kind, &[(0x3D, x[6], 5), (0x2D, x[5], 6), (0x04, x[4], 7)]);
    let [red, green, blue, by] = [red, green, blue, by].map(|value| value << SHIFTS[kind as usize]);
    let colour = match kind {
        5 => [red, green, blue],
        _ => [red, red - green, red - blue],
    };
    let bright = with_major(colour, major);
    Ends::high([bright.map(|channel| channel - by), bright])
}

/// Two bright colours.
fn high_colours(v: &[i32]) -> Ends {
    const SIGNED_BITS: [u32; 8] = [7, 6, 7, 6, 5, 6, 5, 6];
    let major = (v[4] & 0x80) >> 7 | (v[5] & 0x80) >> 6;
    if major == 3 {
        return Ends::high([
            [v[0] << 4, v[2] << 4, (v[4] & 0x7F) << 5],
            [v[1] << 4, v[3] << 4, (v[5] & 0x7F) << 5],
        ]);
    }
    let kind = ((v[1] & 0x80) >> 7 | (v[2] & 0x80) >> 6 | (v[3] & 0x80) >> 5) as u32;
    let x = [
        one_bit(v[2], 6),
        one_bit(v[3], 6),
        one_bit(v[4], 6),
        one_bit(v[5], 6),
        one_bit(v[4], 5),
        one_bit(v[5], 5),
    ];
    let a = v[0]
        | (v[1] & 0x40) << 2
        | scattered(
            kind,
            &[
                (0xA4, x[0], 9),
                (0x08, x[2], 9),
                (0x50, x[4], 9),
                (0x50, x[5], 10),
                (0xA0, x[1], 10),
                (0xC0, x[2], 11),
            ],
        );
    let c = v[1] & 0x3F | scattered(kind, &[(0x04, x[1], 6), (0xE8, x[3], 6), (0x20, x[2], 7)]);
    let b = [
        v[2] & 0x3F | scattered(kind, &[(0x5B, x[0], 6), (0x12, x[2], 7)]),
        v[3] & 0x3F | scattered(kind, &[(0x5B, x[1], 6), (0x12, x[3], 7)]),
    ];
    let unused = 32 - SIGNED_BITS[kind as usize];
    let d = [v[4], v[5]].map(|value| (value & 0x7F) << unused >> unused);
    let up = kind >> 1 ^ 3;
    let [a, c, b0, b1, d0, d1] = [a, c, b[0], b[1], d[0], d[1]].map(|value| value << up);
    let bright = [a, a - b0, a - b1];
    let dark = [a - c, a - b0 - c - d0, a - b1 - c - d1];
    Ends::high([with_major(dark, major), with_major(bright, major)])
}

fn high_alphas(first: i32, second: i32) -> [i32; 2] {
    let kind = one_bit(first, 7) | one_bit(second, 7) << 1;
    let [first, second] = [first & 0x7F, second & 0x7F];
    if kind == 3 {
        return [first << 5, second << 5];
    }
    let first = first | second << (kind + 1) & 0x780;
    let sign = 0x20 >> kind;
    let by = (second & 0x3F >> kind ^ sign) - sign;
    let up = 4 - kind;
    let first = first << up;
    [first, (first + (by << up)).clamp(0, 0xFFF)]
}

fn scrambled(mut seed: u32) -> u32 {
    seed ^= seed >> 15;
    seed = seed.wrapping_sub(seed << 17);
    seed = seed.wrapping_add(seed << 7);
    seed = seed.wrapping_add(seed << 4);
    seed ^= seed >> 5;
    seed = seed.wrapping_add(seed << 16);
    seed ^= seed >> 7;
    seed ^= seed >> 3;
    seed ^= seed << 6;
    seed ^ seed >> 17
}

/// Which of `count` parts the texel at a place is in.
fn part_of(seed: u32, count: u32, place: [u32; 2], is_small: bool) -> usize {
    if count == 1 {
        return 0;
    }
    let [x, y] = place.map(|along| if is_small { along << 1 } else { along });
    let seed = seed + (count - 1) * 1024;
    let random = scrambled(seed);
    let squares = [0, 4, 8, 12, 16, 20, 24, 28].map(|first| {
        let own = random >> first & 0xF;
        own * own
    });
    let by_seed = if seed & 2 != 0 { 4 } else { 5 };
    let by_count = if count == 3 { 6 } else { 5 };
    let shifts = match seed & 1 {
        0 => [by_count, by_seed],
        _ => [by_seed, by_count],
    };
    let sums = [(0, 14), (2, 10), (4, 6), (6, 2)].map(|(first, down): (usize, u32)| {
        let across = squares[first] >> shifts[0];
        let along = squares[first + 1] >> shifts[1];
        (across * x + along * y).wrapping_add(random >> down) & 0x3F
    });
    let mut best = 0;
    for part in 1..count as usize {
        if sums[part] > sums[best] {
            best = part;
        }
    }
    best
}

/// A block taken apart.
struct Block {
    grid: Grid,
    weights: [u32; MOST_WEIGHTS],
    parts: u32,
    seed: u32,
    ends: [Ends; 4],
    /// The channel that has the second plane of weights.
    second_plane: usize,
}

impl Block {
    fn of(whole: u128, size: [u32; 2]) -> Option<Self> {
        let grid = Grid::of(at(whole, 0, 11))?;
        let count = grid.weights();
        let weight_bits = grid.range.size(count);
        let is_too_large = grid.width > size[0] || grid.height > size[1];
        if is_too_large || count > 64 || !(24..=96).contains(&weight_bits) {
            return None;
        }
        let parts = at(whole, 11, 2) + 1;
        if parts == 4 && grid.has_two_planes {
            return None;
        }
        let mut below = 128 - weight_bits;
        let (modes, first) = if parts == 1 {
            ([at(whole, 13, 4); 4], 17)
        } else {
            let own = at(whole, 23, 6);
            if own & 3 == 0 {
                ([own >> 2; 4], 29)
            } else {
                let more = 3 * parts - 4;
                below -= more;
                let all = own >> 2 | at(whole, below, more) << 4;
                let modes = [0, 1, 2, 3].map(|part| {
                    if part >= parts {
                        return 0;
                    }
                    let class = (own & 3) - 1 + (all >> part & 1);
                    class << 2 | all >> (parts + part * 2) & 3
                });
                (modes, 29)
            }
        };
        let second_plane = if grid.has_two_planes {
            below -= 2;
            at(whole, below, 2) as usize
        } else {
            4
        };
        let modes = &modes[..parts as usize];
        let numbers: u32 = modes.iter().map(|mode| ((mode >> 2) + 1) * 2).sum();
        if numbers as usize > MOST_NUMBERS || below < first {
            return None;
        }
        let room = below - first;
        let range = COLOUR_RANGES
            .iter()
            .find(|range| range.size(numbers) <= room)?;
        let mut packed = [Packed::default(); MOST_NUMBERS];
        let packed = &mut packed[..numbers as usize];
        range.unpack(whole, first, packed);
        let mut values = [0; MOST_NUMBERS];
        for (value, number) in values.iter_mut().zip(packed.iter()) {
            *value = range.colour(*number) as i32;
        }
        let mut ends = [Ends::default(); 4];
        let mut next = 0;
        for (own, &mode) in ends.iter_mut().zip(modes) {
            *own = Ends::of(mode, &values[next..]);
            next += (mode as usize / 4 + 1) * 2;
        }
        let mut packed = [Packed::default(); MOST_WEIGHTS];
        let packed = &mut packed[..count as usize];
        grid.range.unpack(whole.reverse_bits(), 0, packed);
        let mut weights = [0; MOST_WEIGHTS];
        for (weight, number) in weights.iter_mut().zip(packed.iter()) {
            *weight = grid.range.weight(*number);
        }
        Some(Self {
            grid,
            weights,
            parts,
            seed: at(whole, 13, 10),
            ends,
            second_plane,
        })
    }

    /// The weight of a texel in one of the planes, between those of the grid around it.
    fn weight(&self, place: [u32; 2], size: [u32; 2], plane: usize) -> u32 {
        let on_grid = |along: u32, size: u32, grid: u32| {
            let scale = (1024 + size / 2) / (size - 1);
            (scale * along * (grid - 1) + 32) >> 6
        };
        let across = on_grid(place[0], size[0], self.grid.width);
        let down = on_grid(place[1], size[1], self.grid.height);
        let [part_across, part_down] = [across & 15, down & 15];
        let both = (part_across * part_down + 8) >> 4;
        let shares = [
            16 + both - part_across - part_down,
            part_across - both,
            part_down - both,
            both,
        ];
        let first = (across >> 4) + (down >> 4) * self.grid.width;
        let planes = if self.grid.has_two_planes { 2 } else { 1 };
        let around = [0, 1, self.grid.width, self.grid.width + 1];
        let sum: u32 = around
            .iter()
            .zip(shares)
            .filter(|&(_, share)| share != 0)
            .map(|(by, share)| {
                let own = (first + by) as usize * planes + plane;
                self.weights.get(own).copied().unwrap_or(0) * share
            })
            .sum();
        (sum + 8) >> 4
    }

    fn texel(&self, place: [u32; 2], size: [u32; 2]) -> Texel {
        let is_small = size[0] * size[1] < 31;
        let own = &self.ends[part_of(self.seed, self.parts, place, is_small)];
        let first = self.weight(place, size, 0);
        let second = match self.grid.has_two_planes {
            true => self.weight(place, size, 1),
            false => first,
        };
        [0, 1, 2, 3].map(|channel: usize| {
            let weight = if channel == self.second_plane {
                second
            } else {
                first
            };
            let is_high = if channel == 3 {
                own.is_alpha_high
            } else {
                own.is_high
            };
            let [from, to] = own.ends.map(|end| {
                let own = end[channel] as u32;
                if is_high { own << 4 } else { own << 8 | own }
            });
            let value = (from * (64 - weight) + to * weight + 32) >> 6;
            match is_high {
                true => from_logarithm(value).to_bits(),
                false => (value as f32 / 65535.0).to_bits(),
            }
        })
    }
}

/// The float whose logarithm is near `value`, sixteen bits.
fn from_logarithm(value: u32) -> f32 {
    let part = value & 0x7FF;
    let part = match part {
        0..512 => 3 * part,
        512..1536 => 4 * part - 512,
        _ => 5 * part - 2048,
    };
    let half = (value >> 11 << 10) + (part >> 3);
    small_to_float(half.min(0x7BFF), 16)
}

fn void(whole: u128, allows_high: bool) -> Texel {
    let is_high = at(whole, 9, 1) != 0;
    if is_high && !allows_high {
        return WRONG;
    }
    [64, 80, 96, 112].map(|first| {
        let own = at(whole, first, 16);
        match is_high {
            true => small_to_float(own, 16).to_bits(),
            false => (own as f32 / 65535.0).to_bits(),
        }
    })
}

/// Decodes a block of `size` texels. Where only the low range is allowed, a block with colours
/// of the high one is wrong.
pub(super) fn decode(bytes: &[u8], size: [u32; 2], allows_high: bool, texels: &mut [Texel]) {
    let mut own = [0; 16];
    own.copy_from_slice(&bytes[..16]);
    let whole = u128::from_le_bytes(own);
    if whole & 0x1FF == VOID {
        texels.fill(void(whole, allows_high));
        return;
    }
    let Some(block) = Block::of(whole, size) else {
        texels.fill(WRONG);
        return;
    };
    let own_ends = &block.ends[..block.parts as usize];
    if !allows_high && own_ends.iter().any(|own| own.is_high) {
        texels.fill(WRONG);
        return;
    }
    let places = (0..size[1]).flat_map(|down| (0..size[0]).map(move |across| [across, down]));
    for (texel, place) in texels.iter_mut().take(MOST_IN_BLOCK).zip(places) {
        *texel = block.texel(place, size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes_of(texel: Texel) -> [u8; 4] {
        texel.map(|channel| (f32::from_bits(channel) * 255.0 + 0.5) as u8)
    }

    #[test]
    fn every_trit_and_quint_word_means_small_numbers() {
        let mut seen = [false; 243];
        for word in 0..256 {
            let own = trits(word);
            assert!(own.iter().all(|&one| one < 3));
            seen[own.iter().fold(0, |sum, &one| sum * 3 + one as usize)] = true;
        }
        assert!(seen.iter().all(|&one| one));
        let mut seen = [false; 125];
        for word in 0..128 {
            let own = quints(word);
            assert!(own.iter().all(|&one| one < 5));
            seen[own.iter().fold(0, |sum, &one| sum * 5 + one as usize)] = true;
        }
        assert!(seen.iter().all(|&one| one));
    }

    #[test]
    fn a_range_reaches_from_the_least_to_the_most() {
        for range in COLOUR_RANGES {
            let more = if range.trits {
                3
            } else if range.quints {
                5
            } else {
                1
            };
            let mut values: Vec<u32> = (0..1 << range.bits)
                .flat_map(|bits| (0..more).map(move |more| range.colour(Packed { bits, more })))
                .collect();
            values.sort_unstable();
            assert_eq!((values[0], values[values.len() - 1]), (0, 255));
            values.dedup();
            assert_eq!(values.len(), more as usize * (1 << range.bits));
        }
        for range in WEIGHT_RANGES {
            let more = if range.trits {
                3
            } else if range.quints {
                5
            } else {
                1
            };
            let mut values: Vec<u32> = (0..1 << range.bits)
                .flat_map(|bits| (0..more).map(move |more| range.weight(Packed { bits, more })))
                .collect();
            values.sort_unstable();
            assert_eq!((values[0], values[values.len() - 1]), (0, 64));
            values.dedup();
            assert_eq!(values.len(), more as usize * (1 << range.bits));
        }
    }

    #[test]
    fn a_void_block_is_one_colour() {
        let mut whole = 0xFFFF_FFFF_FFFF_FDFCu128;
        for (first, value) in [(64, 0xFFFFu128), (80, 0x8080), (96, 0), (112, 0xFFFF)] {
            whole |= value << first;
        }
        let mut texels = [[0; 4]; 36];
        decode(&whole.to_le_bytes(), [6, 6], false, &mut texels);
        assert!(
            texels
                .iter()
                .all(|&one| bytes_of(one) == [255, 128, 0, 255])
        );
    }

    #[test]
    fn a_block_with_a_weight_for_each_texel() {
        let mode = 0b0101_0011;
        let grid = Grid::of(mode).unwrap();
        assert_eq!((grid.width, grid.height), (4, 4));
        let mut whole = u128::from(mode);
        whole |= 8 << 13;
        for (place, value) in [10u128, 200, 20, 100, 30, 50].into_iter().enumerate() {
            whole |= value << (17 + place * 8);
        }
        let bits = grid.range.bits;
        assert!(!grid.range.trits && !grid.range.quints);
        for texel in 0..16u32 {
            let weight = if texel % 4 >= 2 {
                (1 << bits) - 1
            } else {
                0u32
            };
            let turned = u128::from(weight.reverse_bits() >> (32 - bits));
            whole |= turned << (128 - bits * (texel + 1));
        }
        let mut texels = [[0; 4]; 16];
        decode(&whole.to_le_bytes(), [4, 4], false, &mut texels);
        let left = bytes_of(texels[4]);
        let right = bytes_of(texels[7]);
        assert_eq!(left, [10, 20, 30, 255]);
        assert_eq!(right, [200, 100, 50, 255]);
    }

    #[test]
    fn a_block_that_means_nothing_shows() {
        let mut texels = [[0; 4]; 16];
        decode(&[0; 16], [4, 4], true, &mut texels);
        assert!(texels.iter().all(|&texel| texel == WRONG));
    }
}
