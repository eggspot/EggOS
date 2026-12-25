//! What has to be set differently from how the chips wake up, for each of them: mistakes of the
//! hardware that a bit avoids, and settings that make it faster.

use super::chips::{Chip, Family, Shape, Size};
use super::registers::Registers;
use crate::io::RegisterIo;
use alloc::vec::Vec;

/// What a setting does to its register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Set(u32),
    Clear(u32),
    /// The bits of the first become the second.
    Field(u32, u32),
    Put(u32),
    /// The same for registers whose upper half says which bits a write is for.
    On(u32),
    Off(u32),
    Pick(u32, u32),
}

use Change::{Clear, Field, Off, On, Pick, Put, Set};

pub type Setting = (u32, Change);

impl Change {
    /// The word to write, where `read` gives what is there now.
    fn word(self, read: impl FnOnce() -> u32) -> u32 {
        match self {
            Set(bits) => read() | bits,
            Clear(bits) => read() & !bits,
            Field(mask, value) => read() & !mask | value,
            Put(value) => value,
            On(bits) => bits << 16 | bits,
            Off(bits) => bits << 16,
            Pick(mask, value) => mask << 16 | value,
        }
    }
}

/// The words that settings write, with what is in the registers now.
pub fn words<R: RegisterIo>(registers: &Registers<R>, settings: &[Setting]) -> Vec<(u32, u32)> {
    settings
        .iter()
        .map(|&(register, change)| {
            let word = change.word(|| registers.read_one(register as usize));
            (register, word)
        })
        .collect()
}

pub fn apply<R: RegisterIo>(registers: &Registers<R>, settings: &[Setting]) {
    for &(register, change) in settings {
        let word = change.word(|| registers.read_one(register as usize));
        registers.write(register as usize, word);
    }
}

const TABLE_CONTROL: u32 = 0x4090;
const CLOCK_CONTROL: u32 = 0x9424;
const RENDER_CLOCK_GATE: u32 = 2;
const COMMON_SLICE: u32 = 0x7014;
const COMMON_SLICE_3: u32 = 0x7304;
const DEPTH_BLOCKS: u32 = 0x7018;
const CACHE_MODE: u32 = 0x7004;
const DATA_PORT: u32 = 0x7300;
const PREEMPTION: u32 = 0x2580;
const SAMPLER_MODE: u32 = 0xE18C;
const SUBSLICE_7: u32 = 0xE194;
const ROW: u32 = 0xE4F0;
const ROW_2: u32 = 0xE4F4;
const ROW_3: u32 = 0xE49C;
const ROW_4: u32 = 0xE48C;
const CACHE_CONTROL: u32 = 0xB004;
const CACHE_CONTROL_4: u32 = 0xB118;
const CACHE_CONTROL_5: u32 = 0xB158;
const THREAD_START: u32 = 0x20A0;
const STREAM_DEBUG: u32 = 0x20EC;
const LOADS: u32 = 0xE7C8;
const LOADS_HIGH: u32 = 0xE7CC;
const SHADER_SCHEDULER: u32 = 0xE4C4;
const PIXEL_BACK: u32 = 0x7044;
const CACHE_MODE_SUBSLICE: u32 = 0xE420;
const PREEMPTS_BY_GROUP: Change = Pick(6, 2);
const TIMER: u32 = 0x3FF;
const TIMER_LONG: u32 = 0x7F;

fn nine(chip: &Chip) -> Vec<Setting> {
    let is_small = chip.family.is_small_nine();
    let mut all = Vec::from([
        (0x4024, Put(0)),
        (
            0x4DD4,
            Put(if is_small { 0x5FF1_01FF } else { 0x67F1_427F }),
        ),
        (TABLE_CONTROL, Set(1 << 25)),
        (0x4AB0, Set(1 << 18)),
    ]);
    if chip.family != Family::CoffeeLake {
        all.push((TABLE_CONTROL, Set(1 << 8)));
    }
    if !is_small {
        all.extend([(0x4DDC, Set(1 << 31 | 1 << 27)), (0x940C, Set(1 << 14))]);
    }
    all
}

const ELEVEN: &[Setting] = &[
    (0x4024, Put(0)),
    (0x4DD4, Put(0x67F1_427F)),
    (0x4B80, Field(0x300F, 0x1001)),
    (0xB43C, Set(1 << 7 | 1 << 9)),
    (0x4080, Set(1 << 7)),
    (0x4AB8, Set(1 << 31)),
    (0x9434, Set(1 << 3 | 1 << 8)),
    (0x94E4, Set(1 << 5)),
    (0x9524, Set(1 << 16)),
    (0x94D4, Set(3 << 16)),
    (0x9550, Clear(1 << 9)),
];

const TWELVE: &[Setting] = &[
    (0x9550, Set(1 << 9)),
    (CLOCK_CONTROL, Clear(RENDER_CLOCK_GATE)),
];

const ALCHEMIST: &[Setting] = &[
    (0xE90C, Clear(3 << 29)),
    (CLOCK_CONTROL, Clear(RENDER_CLOCK_GATE)),
    (0xCF2C, Set(1 << 3)),
    (0xCF30, Set(1 << 3)),
    (0xCF54, Set(1 << 12 | 1 << 2)),
    (0xB0B4, Set(1 << 19)),
    (0xB188, Set(1 << 3)),
    (0x8724, Set(1 << 30)),
];

const LARGE_ALCHEMIST: &[Setting] = &[(0x9434, Set(1 << 17)), (0x9524, Set(1 << 28))];

const METEOR_LAKE: &[Setting] = &[
    (0xCF2C, Set(1 << 3)),
    (0xCF30, Set(1 << 3)),
    (0x8718, Set(1 << 23)),
    (0xB188, Set(1 << 3)),
    (0x8724, Set(1 << 30)),
];

const XE2: &[Setting] = &[
    (CACHE_CONTROL_5, Field(TIMER, TIMER_LONG)),
    (0x8828, Clear(1 << 18)),
    (0x8828, Set(1 << 23)),
    (0xB108, Set(1 << 28)),
    (0xB104, Set(1 << 20)),
    (0x4148, Clear(0xF)),
];

/// What holds for all of the GPU, until it is reset as a whole.
pub fn whole(chip: &Chip) -> Vec<Setting> {
    match chip.version {
        ..1100 => nine(chip),
        ..1200 => {
            let mut all = Vec::from(ELEVEN);
            if chip.family == Family::ElkhartLake {
                all.retain(|(register, _)| *register != 0x94D4);
            }
            all
        }
        ..1255 => Vec::from(TWELVE),
        ..1270 if chip.size == Size::Large => [ALCHEMIST, LARGE_ALCHEMIST].concat(),
        ..1270 => Vec::from(ALCHEMIST),
        ..2000 => Vec::from(METEOR_LAKE),
        version => {
            let mut all = Vec::from(XE2);
            if version == 2004 {
                all.push((0xB154, Set(1 << 17)));
            }
            all
        }
    }
}

const RENDER_NINE: &[Setting] = &[
    (0x20E0, On(1 << 14)),
    (0x20D4, On(1 << 2)),
    (0xB11C, Set(1 << 2)),
    (CACHE_CONTROL_4, Set(1 << 21)),
    (0xB008, Clear(1)),
    (CACHE_CONTROL_4, Clear(1 << 22)),
    (0xB11C, Clear(1 << 8)),
];

const RENDER_ELEVEN: &[Setting] = &[
    (0x20E0, On(1 << 14)),
    (0x2090, On(1 << 5)),
    (CACHE_CONTROL, Set(0xFC0_0000)),
    (CACHE_CONTROL, Field(0x7F, 1)),
    (0xB404, Field(0xFE0, 0x20)),
    (CACHE_CONTROL_4, Set(1 << 6)),
    (0xB000, Set(1 << 30)),
    (0xB140, Clear(1 << 19)),
    (0x20D4, On(1 << 7)),
    (THREAD_START, Set(1 << 19)),
    (STREAM_DEBUG, On(1 << 1)),
    (SAMPLER_MODE, On(1)),
];

const RENDER_TWELVE: &[Setting] = &[
    (0x20E0, On(1 << 14)),
    (STREAM_DEBUG, On(1 << 1)),
    (ROW_2, On(1 << 14)),
    (THREAD_START, Set(1 << 19)),
    (SAMPLER_MODE, On(1 << 15 | 1)),
    (CACHE_CONTROL, Clear(1 << 7)),
];

const RENDER_TWELVE_SHARED: &[Setting] = &[
    (ROW_2, On(1 << 8)),
    (ROW_4, On(1 << 9)),
    (0x2050, On(1 << 7 | 1 << 12)),
];

const RENDER_ALCHEMIST: &[Setting] = &[
    (0x20E0, On(1 << 14)),
    (SAMPLER_MODE, On(1 << 9 | 1)),
    (ROW_2, On(1 << 15)),
    (0xE5F0, Off(7 << 11)),
    (0xE5F0, On(1 << 3)),
    (STREAM_DEBUG, On(1 << 1)),
    (0xE530, Field(3 << 5, 2 << 5)),
    (LOADS_HIGH, Set(1 << 4 | 1 << 23 | 1 << 26)),
    (0x83B4, On(1 << 4)),
    (LOADS, Set(1 << 30)),
    (ROW_4, On(1 << 11)),
    (ROW_4, Pick(3 << 2, 2 << 2)),
];

const RENDER_SMALL_ALCHEMIST: &[Setting] = &[
    (LOADS_HIGH, Field(7 << 5, 2 << 5)),
    (LOADS, Set(1 << 15)),
    (CACHE_MODE_SUBSLICE, On(1 << 3)),
];

const RENDER_METEOR_LAKE: &[Setting] = &[
    (0x20E0, On(1 << 14)),
    (SAMPLER_MODE, On(1)),
    (0xE5F0, On(1 << 3)),
    (0xE530, Field(3 << 5, 2 << 5)),
    (ROW_3, On(1 << 9)),
    (ROW_2, On(1 << 1)),
    (ROW_4, Pick(3 << 2, 2 << 2)),
];

const RENDER_XE2: &[Setting] = &[
    (LOADS, Set(1 << 13)),
    (LOADS_HIGH, Set(1 << 15 | 1 << 12)),
    (ROW_3, On(1 << 14)),
    (ROW_4, On(1 << 9)),
    (ROW, On(1 << 1)),
    (SUBSLICE_7, On(1 << 6)),
];

const RENDER_BATTLEMAGE: &[Setting] = &[
    (PIXEL_BACK, On(1 << 10 | 1 << 5)),
    (LOADS, Set(1 << 26)),
    (SHADER_SCHEDULER, On(1 << 12)),
];

const RENDER_LUNAR_LAKE: &[Setting] = &[(SHADER_SCHEDULER, On(1 << 11))];

const RENDER_XE3: &[Setting] = &[(SUBSLICE_7, On(1 << 6))];

/// What the engines that run shaders need, after each of their resets.
pub fn shaders(chip: &Chip) -> Vec<Setting> {
    match chip.version {
        ..1100 => {
            let mut all = Vec::from(RENDER_NINE);
            match chip.family {
                Family::Broxton => all.push((0x20E4, On(1 << 10))),
                Family::GeminiLake => {}
                _ => all.push((CACHE_CONTROL, Set(1 << 7))),
            }
            if chip.family.is_small_nine() {
                all.push((0xB100, Field(0x3FF << 14, 31 << 19 | 1 << 14)));
            }
            all
        }
        ..1200 => Vec::from(RENDER_ELEVEN),
        ..1210 => [RENDER_TWELVE, RENDER_TWELVE_SHARED].concat(),
        ..1255 => Vec::from(RENDER_TWELVE),
        ..1270 if chip.size == Size::Small => [RENDER_ALCHEMIST, RENDER_SMALL_ALCHEMIST].concat(),
        ..1270 => Vec::from(RENDER_ALCHEMIST),
        ..2000 => Vec::from(RENDER_METEOR_LAKE),
        2001 => [RENDER_XE2, RENDER_BATTLEMAGE].concat(),
        ..3000 => [RENDER_XE2, RENDER_LUNAR_LAKE].concat(),
        _ => Vec::from(RENDER_XE3),
    }
}

/// What every engine needs, by the distance from its first register.
pub fn every_engine(chip: &Chip) -> &'static [Setting] {
    match chip.version {
        ..2000 => &[],
        ..3000 => &[(0xD4, On(1 << 7 | 1 << 14 | 1 << 15)), (0x50, On(1 << 12))],
        _ => &[(0xD4, On(1 << 7)), (0x50, On(1 << 12))],
    }
}

const CONTEXT_NINE: &[Setting] = &[
    (ROW, On(1 << 15 | 1 << 8)),
    (SUBSLICE_7, On(1 << 4 | 1 << 2)),
    (CACHE_MODE, On(1 << 6 | 1 << 1)),
    (0xE188, Off(1 << 3)),
    (DATA_PORT, On(1 << 5 | 1 << 15 | 1 << 4)),
    (0xE180, On(1 << 13)),
    (PREEMPTION, Off(1)),
    (PREEMPTION, Pick(6, 4)),
];

const CONTEXT_NINE_LARGE: &[Setting] = &[
    (COMMON_SLICE, On(1 << 13)),
    (SUBSLICE_7, On(1 << 8)),
    (0xE184, On(1 << 1)),
];

const CONTEXT_ELEVEN: &[Setting] = &[
    (0x7034, Put(1 << 9)),
    (0xE5F4, On(1 << 4)),
    (CACHE_MODE_SUBSLICE, On(1 << 4)),
    (PREEMPTION, PREEMPTS_BY_GROUP),
    (SAMPLER_MODE, On(1 << 5)),
    (ROW_4, On(1 << 7)),
];

const CONTEXT_TWELVE: &[Setting] = &[
    (COMMON_SLICE_3, On(1 << 9)),
    (PREEMPTION, PREEMPTS_BY_GROUP),
    (0x6604, Put(4 << 16 | 0xE0 << 24)),
];

const CONTEXT_ALCHEMIST: &[Setting] = &[
    (0x6208, On(1 << 5)),
    (CACHE_CONTROL_5, Field(TIMER, TIMER_LONG)),
    (0x6604, Field(0xFF << 16, 4 << 16)),
    (0x731C, On(1 << 14)),
    (0x83A4, Pick(0xFFFF, 0x4000)),
    (0x703C, On(1 << 5)),
    (CACHE_MODE, On(1 << 11)),
    (PIXEL_BACK, On(1 << 5)),
];

const CONTEXT_METEOR_LAKE: &[Setting] = &[
    (0x6208, On(1 << 5)),
    (CACHE_CONTROL_5, Field(TIMER, TIMER_LONG)),
    (0x6604, Field(0xFF << 16, 4 << 16)),
    (0x26C0, Field(TIMER, TIMER)),
    (CACHE_MODE, On(1 << 11)),
    (PIXEL_BACK, On(1 << 5)),
];

const CONTEXT_XE2: &[Setting] = &[
    (0x83A8, On(1 << 13)),
    (0x7010, On(1 << 14)),
    (0x6208, On(1 << 5)),
    (0x5588, On(1 << 10)),
    (0x6210, Set(1 << 16 | 1 << 15)),
    (0x62A8, On(1 << 9 | 1 << 6)),
];

const CONTEXT_XE3: &[Setting] = &[(0x6208, On(1 << 5))];

/// What belongs to the state of each context that draws. Each of its submissions starts with
/// it.
pub fn context(chip: &Chip, shape: &Shape) -> Vec<Setting> {
    match chip.version {
        ..1100 => {
            let mut all = Vec::from(CONTEXT_NINE);
            if chip.shares_cache() {
                all.extend(CONTEXT_NINE_LARGE);
            } else {
                all.push((0x5588, On(1 << 9)));
            }
            if chip.family != Family::Skylake {
                all.push((COMMON_SLICE, On(1 << 8)));
            }
            match chip.family {
                Family::KabyLake | Family::CoffeeLake => all.push((0xE100, On(1 << 4))),
                Family::Broxton => all.push((ROW, On(1 << 5))),
                Family::Skylake => all.extend(even_out(shape)),
                _ => {}
            }
            all
        }
        ..1200 => Vec::from(CONTEXT_ELEVEN),
        ..1210 => {
            let mut all = Vec::from(CONTEXT_TWELVE);
            all.extend([(DEPTH_BLOCKS, On(1 << 13)), (DATA_PORT, On(1 << 6))]);
            all
        }
        ..1255 => {
            let mut all = Vec::from(CONTEXT_TWELVE);
            all.extend([(COMMON_SLICE_3, Off(1 << 12)), (DEPTH_BLOCKS, On(1 << 14))]);
            all
        }
        ..1270 => Vec::from(CONTEXT_ALCHEMIST),
        ..2000 => Vec::from(CONTEXT_METEOR_LAKE),
        ..3000 => {
            let mut all = Vec::from(CONTEXT_XE2);
            all.push(match chip.version {
                2001 => (0x6204, On(1 << 8)),
                _ => (0x6204, On(1 << 6)),
            });
            if chip.version == 2001 {
                all.push((0x6210, Field(0x3F << 20, 0x3F << 20)));
            } else {
                all.push((PIXEL_BACK, On(1 << 10 | 1 << 5)));
            }
            all
        }
        _ => Vec::from(CONTEXT_XE3),
    }
}

/// Gives the subslice that lacks an execution unit less work.
fn even_out(shape: &Shape) -> Option<Setting> {
    const SHARES: u32 = 0x7008;
    let mut value = 0;
    for (slice, uneven) in shape.uneven.iter().enumerate() {
        if uneven.is_power_of_two() {
            value |= 3u32.saturating_sub(uneven.trailing_zeros()) << (2 * slice);
        }
    }
    (value != 0).then_some((SHARES, Pick(0x3F, value)))
}

const READS: u32 = 1 << 28;
const FOUR: u32 = 1;
const PIXEL_COUNT: u32 = 0x2348 | READS | FOUR;

/// The registers beyond the usual ones that programs' commands may write, or read.
pub fn open_registers(chip: &Chip) -> &'static [u32] {
    match chip.version {
        ..1100 if chip.family == Family::CoffeeLake => &[
            0x2248,
            PREEMPTION,
            COMMON_SLICE_3,
            COMMON_SLICE,
            PIXEL_COUNT,
        ],
        ..1100 => &[
            0x2248,
            PREEMPTION,
            COMMON_SLICE_3,
            COMMON_SLICE,
            CACHE_CONTROL_4,
        ],
        ..1200 => &[SUBSLICE_7, SAMPLER_MODE, 0x731C, PIXEL_COUNT],
        ..1255 => &[PIXEL_COUNT, 0x7010, DEPTH_BLOCKS, COMMON_SLICE_3],
        ..1270 => &[COMMON_SLICE_3, 0x7010],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_keeps_the_other_bits() {
        assert_eq!(Set(4).word(|| 3), 7);
        assert_eq!(Clear(2).word(|| 7), 5);
        assert_eq!(Field(0xF0, 0x20).word(|| 0xAB), 0x2B);
        assert_eq!(On(4).word(|| unreachable!()), 0x4_0004);
        assert_eq!(Off(4).word(|| unreachable!()), 0x4_0000);
        assert_eq!(Pick(6, 2).word(|| unreachable!()), 0x6_0002);
    }

    #[test]
    fn a_subslice_with_seven_units_gets_less() {
        let shape = Shape {
            uneven: [0b010, 0b011, 0b100],
            ..Shape::default()
        };
        let expected = 2 | 1 << 4;
        assert_eq!(even_out(&shape), Some((0x7008, Pick(0x3F, expected))));
        assert_eq!(even_out(&Shape::default()), None);
    }

    #[test]
    fn programs_get_no_more_registers_than_there_is_room_for() {
        const ROOM: usize = 12;
        for device in [0x1912, 0x3E92, 0x8A52, 0x9A49, 0x56A0, 0x7D55, 0xE20B] {
            let chip = Chip::of(device).unwrap();
            assert!(open_registers(&chip).len() <= ROOM);
        }
    }
}
