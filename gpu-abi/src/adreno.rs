//! What the kernel tells of an Adreno GPU, by the place in [`crate::Info::facts`].

/// The chip's number as its registers have it: 0x06030001 for an Adreno 630.
pub const CHIP: usize = 0;
/// The bytes of the memory for tiles, and the address it has for the GPU, two halves.
pub const TILE_MEMORY_BYTES: usize = 1;
pub const TILE_MEMORY_LOW: usize = 2;
pub const TILE_MEMORY_HIGH: usize = 3;
/// The highest bank bit, and which levels of banks are mixed, as the memory has it.
pub const HIGHEST_BANK_BIT: usize = 4;
pub const BANK_SWIZZLE: usize = 5;
/// Compressed images: the version of the scheme.
pub const COMPRESSION_VERSION: usize = 6;
/// Color cache units and shader processors.
pub const COLOUR_UNITS: usize = 7;
pub const SHADER_PROCESSORS: usize = 8;
