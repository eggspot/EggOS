//! What the kernel tells of an Intel GPU, by the place in [`crate::Info::facts`].

/// The version of the graphics engine times 100: 900 for Skylake, 1255 for DG2, 2004 for Xe2.
pub const GRAPHICS_VERSION: usize = 0;
pub const STEPPING: usize = 1;
/// Slices, subslices, execution units in a subslice, and threads in each.
pub const SLICES: usize = 2;
pub const SUBSLICES: usize = 3;
pub const EXECUTION_UNITS: usize = 4;
pub const THREADS: usize = 5;
/// The kilobytes of the third level cache, and of the unified return buffer.
pub const CACHE_KILOBYTES: usize = 6;
pub const RETURN_BUFFER_KILOBYTES: usize = 7;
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
/// Which subslices work, a bit each.
pub const SUBSLICE_MASK: usize = 16;

pub mod flag {
    /// The third level cache is shared with the processor.
    pub const SHARES_CACHE: u32 = 1;
    pub const HAS_LOCAL_MEMORY: u32 = 1 << 1;
    /// Compression keeps its data in memory of its own beside the image's.
    pub const HAS_FLAT_COMPRESSION: u32 = 1 << 2;
    /// Images of the older kinds of tiles have their addresses mixed.
    pub const SWIZZLES: u32 = 1 << 3;
}
