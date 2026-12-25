//! What the kernel tells of an AMD GPU, by the place in [`crate::Info::facts`].

/// The version of the graphics engine: major, minor and stepping, eight bits each.
pub const GRAPHICS_VERSION: usize = 0;
/// Of the memory controller, the system DMA and the video engine, the same way.
pub const MEMORY_VERSION: usize = 1;
pub const COPY_VERSION: usize = 2;
pub const VIDEO_VERSION: usize = 3;
/// Shader engines, arrays in each, compute units in each array at most, and render backends in
/// all.
pub const SHADER_ENGINES: usize = 4;
pub const SHADER_ARRAYS: usize = 5;
pub const COMPUTE_UNITS: usize = 6;
pub const RENDER_BACKENDS: usize = 7;
/// Which render backends work, a bit each.
pub const RENDER_BACKEND_MASK: usize = 8;
/// `GB_ADDR_CONFIG`: how addresses go to pipes and banks.
pub const ADDRESS_CONFIG: usize = 9;
/// The waves a SIMD keeps, SIMDs in a compute unit, and scalar and vector registers in each.
pub const WAVES_PER_SIMD: usize = 10;
pub const SIMDS_PER_UNIT: usize = 11;
pub const SCALAR_REGISTERS: usize = 12;
pub const VECTOR_REGISTERS: usize = 13;
/// The high halves of the addresses of the apertures for shared and scratch memory.
pub const SHARED_APERTURE: usize = 14;
pub const SCRATCH_APERTURE: usize = 15;
/// The bytes of the second level cache, how many blocks it has, and the bytes of a line.
pub const CACHE_BYTES: usize = 16;
pub const CACHE_BLOCKS: usize = 17;
pub const CACHE_LINE_BYTES: usize = 18;
/// Bytes of the on-chip buffer for attributes and positions, for each shader engine.
pub const ATTRIBUTE_RING_BYTES: usize = 19;
/// `PA_SC_TILE_STEERING_OVERRIDE` as the kernel left it.
pub const TILE_STEERING: usize = 20;
/// Whether the GPU is part of a processor and shares its memory.
pub const IS_IN_PROCESSOR: usize = 21;
/// Which compute units work, for up to 16 arrays, engine after engine.
pub const UNIT_MASKS: usize = 24;

/// The kind of a mapping, in the bits from [`crate::access::KIND_SHIFT`] on, whose memory RDNA 4
/// compresses by itself.
pub const KIND_COMPRESSED: u32 = 1;
