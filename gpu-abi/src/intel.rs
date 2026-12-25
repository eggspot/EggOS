//! What the kernel tells of an Intel GPU, by the place in [`crate::Info::facts`].

/// The version of the graphics engine times 100: 900 for Skylake, 1255 for DG2, 2004 for Xe2.
pub const GRAPHICS_VERSION: usize = 0;
pub const STEPPING: usize = 1;
/// Slices, subslices, execution units in a subslice, and threads in each.
pub const SLICES: usize = 2;
pub const SUBSLICES: usize = 3;
pub const EXECUTION_UNITS: usize = 4;
pub const THREADS: usize = 5;
/// How many banks the third level cache has.
pub const CACHE_BANKS: usize = 6;
/// One of [`family`].
pub const FAMILY: usize = 7;
/// Bits as `flag` names them.
pub const FLAGS: usize = 8;
/// The index into the memory table for memory that is cached, isn't, and is shown on a screen.
pub const CACHED_KIND: usize = 9;
pub const UNCACHED_KIND: usize = 10;
pub const SCREEN_KIND: usize = 11;
/// The most threads each stage may have: vertex, fragment and compute.
pub const VERTEX_THREADS: usize = 12;
pub const FRAGMENT_THREADS: usize = 13;
pub const COMPUTE_THREADS: usize = 14;
/// Which subslices work, a bit each, in as many words as are needed: four bits for each slice
/// of Skylake to Comet Lake.
pub const SUBSLICE_MASK: usize = 16;

/// Which chips these are, where the version of the graphics engine doesn't say enough.
pub mod family {
    pub const SKYLAKE: u32 = 0;
    pub const KABY_LAKE: u32 = 1;
    pub const COFFEE_LAKE: u32 = 2;
    pub const BROXTON: u32 = 3;
    pub const GEMINI_LAKE: u32 = 4;
    pub const ICE_LAKE: u32 = 5;
    pub const ELKHART_LAKE: u32 = 6;
    pub const TIGER_LAKE: u32 = 7;
    pub const ROCKET_LAKE: u32 = 8;
    pub const ALDER_LAKE: u32 = 9;
    pub const IRIS_XE_MAX: u32 = 10;
    pub const ALCHEMIST: u32 = 11;
    pub const METEOR_LAKE: u32 = 12;
    pub const ARROW_LAKE: u32 = 13;
    pub const LUNAR_LAKE: u32 = 14;
    pub const BATTLEMAGE: u32 = 15;
    pub const PANTHER_LAKE: u32 = 16;
}

pub mod flag {
    /// The third level cache is shared with the processor.
    pub const SHARES_CACHE: u32 = 1;
    pub const HAS_LOCAL_MEMORY: u32 = 1 << 1;
    /// Compression keeps its data in memory of its own beside the image's.
    pub const HAS_FLAT_COMPRESSION: u32 = 1 << 2;
    /// Images of the older kinds of tiles have their addresses mixed.
    pub const SWIZZLES: u32 = 1 << 3;
}
