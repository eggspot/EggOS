//! Which of Intel's GPUs there are, and how much of each works.

use super::registers::Registers;
use crate::io::RegisterIo;
use alloc::vec::Vec;
use eggos_gpu_abi::intel::family;

/// A family of chips whose GPUs are set up alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Family {
    Skylake,
    KabyLake,
    CoffeeLake,
    Broxton,
    GeminiLake,
    IceLake,
    ElkhartLake,
    TigerLake,
    RocketLake,
    AlderLake,
    IrisXeMax,
    Alchemist,
    MeteorLake,
    ArrowLake,
    LunarLake,
    Battlemage,
    PantherLake,
}

/// The large one of the Alchemist chips, and the small one that most cards have.
const LARGE_ALCHEMISTS: &[u16] = &[
    0x5690, 0x5691, 0x5692, 0x56A0, 0x56A1, 0x56A2, 0x56BE, 0x56BF, 0x56C0, 0x56C2,
];
const SMALL_ALCHEMISTS: &[u16] = &[
    0x5693, 0x5694, 0x5695, 0x56A5, 0x56A6, 0x56B0, 0x56B1, 0x56BA, 0x56BB, 0x56BC, 0x56BD, 0x56C1,
];

impl Family {
    fn of(device: u16) -> Option<Self> {
        Some(match device {
            0x7D41 | 0x7D51 | 0x7D67 | 0x7DD1 | 0xB640 => Self::ArrowLake,
            0x87CA => Self::CoffeeLake,
            0x0A84 | 0x1A84 | 0x1A85 | 0x5A84 | 0x5A85 => Self::Broxton,
            0x3184 | 0x3185 => Self::GeminiLake,
            0x4905..=0x4909 => Self::IrisXeMax,
            _ => match device >> 8 {
                0x19 => Self::Skylake,
                0x59 | 0x87 => Self::KabyLake,
                0x3E | 0x9B => Self::CoffeeLake,
                0x8A => Self::IceLake,
                0x45 | 0x4E => Self::ElkhartLake,
                0x9A => Self::TigerLake,
                0x4C => Self::RocketLake,
                0x46 | 0xA7 => Self::AlderLake,
                0x56 => Self::Alchemist,
                0x7D => Self::MeteorLake,
                0x64 => Self::LunarLake,
                0xE2 => Self::Battlemage,
                0xB0 | 0xFD => Self::PantherLake,
                _ => return None,
            },
        })
    }

    /// The version of the graphics engine times 100; later chips say it themselves too.
    const fn version(self) -> u32 {
        match self {
            Self::Skylake
            | Self::KabyLake
            | Self::CoffeeLake
            | Self::Broxton
            | Self::GeminiLake => 900,
            Self::IceLake | Self::ElkhartLake => 1100,
            Self::TigerLake | Self::RocketLake | Self::AlderLake => 1200,
            Self::IrisXeMax => 1210,
            Self::Alchemist => 1255,
            Self::MeteorLake => 1270,
            Self::ArrowLake => 1274,
            Self::Battlemage => 2001,
            Self::LunarLake => 2004,
            Self::PantherLake => 3000,
        }
    }

    pub const fn number(self) -> u32 {
        match self {
            Self::Skylake => family::SKYLAKE,
            Self::KabyLake => family::KABY_LAKE,
            Self::CoffeeLake => family::COFFEE_LAKE,
            Self::Broxton => family::BROXTON,
            Self::GeminiLake => family::GEMINI_LAKE,
            Self::IceLake => family::ICE_LAKE,
            Self::ElkhartLake => family::ELKHART_LAKE,
            Self::TigerLake => family::TIGER_LAKE,
            Self::RocketLake => family::ROCKET_LAKE,
            Self::AlderLake => family::ALDER_LAKE,
            Self::IrisXeMax => family::IRIS_XE_MAX,
            Self::Alchemist => family::ALCHEMIST,
            Self::MeteorLake => family::METEOR_LAKE,
            Self::ArrowLake => family::ARROW_LAKE,
            Self::LunarLake => family::LUNAR_LAKE,
            Self::Battlemage => family::BATTLEMAGE,
            Self::PantherLake => family::PANTHER_LAKE,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Skylake => "Intel HD Graphics 500 Series",
            Self::KabyLake => "Intel HD Graphics 600 Series",
            Self::CoffeeLake => "Intel UHD Graphics 600 Series",
            Self::Broxton => "Intel HD Graphics (Apollo Lake)",
            Self::GeminiLake => "Intel UHD Graphics (Gemini Lake)",
            Self::IceLake => "Intel Iris Plus Graphics",
            Self::ElkhartLake => "Intel UHD Graphics (Jasper Lake)",
            Self::TigerLake => "Intel Iris Xe Graphics (Tiger Lake)",
            Self::RocketLake => "Intel UHD Graphics 700 Series",
            Self::AlderLake => "Intel Iris Xe Graphics",
            Self::IrisXeMax => "Intel Iris Xe MAX Graphics",
            Self::Alchemist => "Intel Arc A-Series Graphics",
            Self::MeteorLake => "Intel Arc Graphics (Meteor Lake)",
            Self::ArrowLake => "Intel Arc Graphics (Arrow Lake)",
            Self::LunarLake => "Intel Arc 100V Graphics",
            Self::Battlemage => "Intel Arc B-Series Graphics",
            Self::PantherLake => "Intel Arc Graphics (Panther Lake)",
        }
    }

    /// The small ones of Atom's kind, which don't share the processor's last cache.
    pub const fn is_small_nine(self) -> bool {
        matches!(self, Self::Broxton | Self::GeminiLake)
    }
}

/// Which of the Alchemist chips one is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Large,
    Small,
    Middle,
}

/// A GPU by what PCI, and then the GPU itself, says of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chip {
    pub family: Family,
    /// The version of the graphics engine times 100.
    pub version: u32,
    pub size: Size,
}

const VERSION_REGISTER: usize = 0xD8C;

impl Chip {
    pub fn of(device: u16) -> Option<Self> {
        let family = Family::of(device)?;
        let size = if LARGE_ALCHEMISTS.contains(&device) {
            Size::Large
        } else if SMALL_ALCHEMISTS.contains(&device) {
            Size::Small
        } else {
            Size::Middle
        };
        Some(Self {
            family,
            version: family.version(),
            size,
        })
    }

    /// Asks the chips that know it which version their graphics engine has.
    pub fn read_version<R: RegisterIo>(&mut self, registers: &R) {
        if self.version < 1270 {
            return;
        }
        let word = registers.read32(VERSION_REGISTER);
        let version = (word >> 22) * 100 + (word >> 14 & 0xFF);
        if (1270..4000).contains(&version) {
            self.version = version;
        }
    }

    /// Whether it has memory of its own.
    pub const fn has_local_memory(&self) -> bool {
        matches!(
            self.family,
            Family::IrisXeMax | Family::Alchemist | Family::Battlemage
        )
    }

    /// Whether it shares the processor's last cache.
    pub const fn shares_cache(&self) -> bool {
        self.version < 1210 && !self.family.is_small_nine()
    }

    /// Whether compute shaders have an engine of their own.
    pub const fn has_compute_engine(&self) -> bool {
        self.version >= 1255
    }

    /// Whether a page can be mapped that reads zeros and drops writes.
    pub const fn has_null_pages(&self) -> bool {
        self.version >= 1255
    }

    /// Whether pages can be mapped for reading only.
    pub const fn has_read_only_pages(&self) -> bool {
        self.version < 1100 || self.version >= 1255
    }

    /// The levels of its page tables.
    pub const fn table_levels(&self) -> usize {
        if self.version >= 2000 { 5 } else { 4 }
    }

    /// The bits of an address of a program.
    pub const fn address_bits(&self) -> u32 {
        match self.family {
            Family::ElkhartLake => 36,
            _ => 47,
        }
    }
}

/// How many of a GPU's parts work.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Shape {
    pub slices: u32,
    /// Which subslices work, and how many bits each slice has.
    pub masks: [u32; 3],
    pub slice_bits: u32,
    /// The execution units of a subslice, and the threads of each.
    pub processors: u32,
    pub threads: u32,
    pub banks: u32,
    /// Subslices of Skylake's kind where one execution unit of the eight doesn't work.
    pub uneven: [u32; 3],
}

const FUSE_NINE: usize = 0x9120;
const PROCESSORS: usize = 0x9134;
const SUBSLICES: usize = 0x913C;
const COMPUTE_SUBSLICES: usize = 0x9144;
const MORE_SUBSLICES: [usize; 2] = [0x9150, 0x9154];
const MORE_COMPUTE_SUBSLICES: [usize; 2] = [0x9148, 0x914C];
pub(super) const CACHE_FUSE: usize = 0x9118;
pub(super) const CACHE_FUSE_XE: usize = 0x9114;

impl Shape {
    pub fn read<R: RegisterIo>(chip: &Chip, registers: &R) -> Self {
        let read = |register| registers.read32(register);
        let threads = match chip.version {
            _ if chip.family.is_small_nine() => 6,
            ..1255 => 7,
            _ => 8,
        };
        let mut own = Self {
            slices: 1,
            threads,
            slice_bits: 32,
            ..Self::default()
        };
        match chip.version {
            ..1100 => own.read_nine(chip, registers),
            ..1200 => {
                let most = if chip.family == Family::IceLake { 8 } else { 4 };
                own.masks[0] = !read(SUBSLICES) & ((1 << most) - 1);
                own.processors = (!read(PROCESSORS) & 0xFF).count_ones();
                own.banks = match (chip.family, own.subslices()) {
                    (Family::ElkhartLake, _) => 4,
                    (_, 7..) => 8,
                    _ => 6,
                };
            }
            ..1255 => {
                own.masks[0] = read(SUBSLICES) & 0x3F;
                own.processors = 2 * (!read(PROCESSORS) & 0xFF).count_ones();
                own.banks = (!read(CACHE_FUSE) & 0xFF).count_ones();
            }
            version => {
                own.masks[0] = read(SUBSLICES) | read(COMPUTE_SUBSLICES);
                if version >= 3000 {
                    for at in 0..2 {
                        own.masks[at + 1] =
                            read(MORE_SUBSLICES[at]) | read(MORE_COMPUTE_SUBSLICES[at]);
                    }
                }
                let working = (read(PROCESSORS) & 0xFF).count_ones();
                own.processors = if version >= 2000 {
                    working
                } else {
                    2 * working
                };
                own.banks = banks(version, read(CACHE_FUSE), read(CACHE_FUSE_XE));
            }
        }
        own
    }

    fn read_nine<R: RegisterIo>(&mut self, chip: &Chip, registers: &R) {
        const SLICE_BITS: u32 = 4;
        let fuse = registers.read32(FUSE_NINE);
        let is_small = chip.family.is_small_nine();
        let most = if is_small { 3 } else { 4 };
        let slices = if is_small { 1 } else { fuse >> 25 & 7 };
        let subslices = !(fuse >> 20) & ((1 << most) - 1);
        let mut processors = 0;
        for slice in (0..3).filter(|slice| slices & 1 << slice != 0) {
            self.masks[0] |= subslices << (SLICE_BITS * slice);
            let off = registers.read32(PROCESSORS + 4 * slice as usize);
            for subslice in (0..most).filter(|subslice| subslices & 1 << subslice != 0) {
                let working = (!(off >> (8 * subslice)) & 0xFF).count_ones();
                processors += working;
                if working == 7 {
                    self.uneven[slice as usize] |= 1 << subslice;
                }
            }
        }
        self.slices = slices.count_ones();
        self.slice_bits = SLICE_BITS;
        self.processors = processors.div_ceil(self.subslices().max(1));
        self.banks = match (chip.family, self.slices, subslices.count_ones()) {
            (Family::Broxton, _, 2) => 1,
            (Family::Broxton | Family::GeminiLake, _, _) => 2,
            (_, 1, ..=2) => 2,
            (_, slices, _) => 4 * slices,
        };
    }

    /// How many subslices work.
    pub fn subslices(&self) -> u32 {
        self.masks.iter().map(|mask| mask.count_ones()).sum()
    }

    /// The slice and the subslice in it of the first that works.
    pub fn first(&self, slice_bits: u32) -> (u32, u32) {
        let bit = self
            .masks
            .iter()
            .zip(0u32..)
            .find(|(mask, _)| **mask != 0)
            .map_or(0, |(mask, word)| word * 32 + mask.trailing_zeros());
        (bit / slice_bits, bit % slice_bits)
    }

    /// Which groups of so many subslices have one that works.
    pub fn groups(&self, bits: u32) -> Vec<u32> {
        let all = (1u32 << bits) - 1;
        (0..32 / bits)
            .filter(|group| self.masks[0] >> (group * bits) & all != 0)
            .collect()
    }
}

fn banks(version: u32, fuse: u32, more: u32) -> u32 {
    match version {
        ..1270 => 8 * (fuse & 0xF).count_ones(),
        ..2000 => 2 * (more >> 4 & 7).count_ones() * (fuse & 0xF).count_ones(),
        _ => (fuse >> 4 & 0xF).count_ones() * (fuse >> 16).count_ones(),
    }
}

/// The request for the engines' power that names all slices and subslices: some chips leave a
/// part of them off without it.
pub fn power_request(chip: &Chip, shape: &Shape) -> u32 {
    const ENABLED: u32 = 1 << 31;
    const COUNTS_SLICES: u32 = 1 << 18;
    const COUNTS_SUBSLICES: u32 = 1 << 11;
    const ELEVEN_SMALL_HALF: u32 = 4;
    let subslices = shape.subslices();
    let processors = shape.processors;
    let own = processors << 4 | processors;
    match chip.version {
        ..1100 if chip.family.is_small_nine() => match subslices {
            ..=1 => ENABLED | own,
            _ => ENABLED | COUNTS_SUBSLICES | subslices << 8 | own,
        },
        ..1100 => match shape.slices {
            ..=1 => ENABLED | own,
            slices => ENABLED | COUNTS_SLICES | slices << 15 | own,
        },
        ..1200 => {
            let half = ELEVEN_SMALL_HALF.min(subslices / 2);
            let (slices, own_subslices) = match subslices > half {
                true => (2, 0),
                false => (1, COUNTS_SUBSLICES | subslices << 8),
            };
            ENABLED | COUNTS_SLICES | slices << 12 | own_subslices | own
        }
        ..1255 => ENABLED | COUNTS_SLICES | 1 << 12,
        _ => 0,
    }
}

/// How often a second the GPU's clock ticks.
pub fn clock_frequency<R: RegisterIo>(chip: &Chip, registers: &Registers<R>) -> u64 {
    const CLOCK_MODE: usize = 0xA26C;
    const OVERRIDE: usize = 0x4_4074;
    const POWER_CONFIG: usize = 0xD00;
    const MILLION: u64 = 1_000_000;
    let mode = registers.read(CLOCK_MODE);
    if mode & 1 != 0 {
        let word = registers.read(OVERRIDE);
        let whole = u64::from(word & 0x3FF) + 1;
        let part = u64::from(word >> 12 & 0xF) + 1;
        return whole * MILLION + MILLION / part;
    }
    let (crystal, shift) = match chip.version {
        ..1100 => {
            let crystal = match chip.family.is_small_nine() {
                true => 19_200_000,
                false => 24_000_000,
            };
            (crystal, mode >> 1 & 3)
        }
        _ => {
            let config = registers.read(POWER_CONFIG);
            let crystal = match config >> 3 & 7 {
                0 => 24_000_000,
                1 => 19_200_000,
                2 => 38_400_000,
                _ => 25_000_000,
            };
            (crystal, config >> 1 & 3)
        }
    };
    crystal >> (3 - shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_chip_is_known_by_its_number() {
        let family = |device| Chip::of(device).map(|chip| (chip.family, chip.version));
        assert_eq!(family(0x1912), Some((Family::Skylake, 900)));
        assert_eq!(family(0x5A85), Some((Family::Broxton, 900)));
        assert_eq!(family(0x5917), Some((Family::KabyLake, 900)));
        assert_eq!(family(0x4571), Some((Family::ElkhartLake, 1100)));
        assert_eq!(family(0x4680), Some((Family::AlderLake, 1200)));
        assert_eq!(family(0x4905), Some((Family::IrisXeMax, 1210)));
        assert_eq!(family(0x7D51), Some((Family::ArrowLake, 1274)));
        assert_eq!(family(0xE20B), Some((Family::Battlemage, 2001)));
        assert_eq!(family(0x1234), None);
        assert_eq!(Chip::of(0x56A0).map(|chip| chip.size), Some(Size::Large));
        assert_eq!(Chip::of(0x56A5).map(|chip| chip.size), Some(Size::Small));
    }

    #[test]
    fn power_is_asked_for_everything() {
        let chip = Chip::of(0x1932).unwrap();
        let shape = Shape {
            slices: 3,
            masks: [0x777, 0, 0],
            slice_bits: 4,
            processors: 8,
            threads: 7,
            banks: 12,
            uneven: [0; 3],
        };
        assert_eq!(shape.subslices(), 9);
        assert_eq!(shape.first(4), (0, 0));
        let request = 1 << 31 | 1 << 18 | 3 << 15 | 0x88;
        assert_eq!(power_request(&chip, &shape), request);
        assert_eq!(power_request(&Chip::of(0x56A0).unwrap(), &shape), 0);
    }
}
