//! What the kernel tells of a Mali GPU, by the place in [`crate::Info::facts`]: mostly its
//! registers as they are.

pub const GPU_ID: usize = 0;
/// `GPU_ID`'s architecture, 9 for a G57 to 14 for a G1.
pub const ARCHITECTURE: usize = 1;
pub const CORE_FEATURES: usize = 2;
pub const TILER_FEATURES: usize = 3;
pub const MEMORY_FEATURES: usize = 4;
pub const THREAD_FEATURES: usize = 5;
pub const MOST_THREADS: usize = 6;
pub const MOST_TASK_THREADS: usize = 7;
pub const THREAD_STORAGE: usize = 8;
pub const TEXTURE_FEATURES: usize = 9;
/// Which shader cores work, two halves, and how many.
pub const SHADER_CORES_LOW: usize = 13;
pub const SHADER_CORES_HIGH: usize = 14;
pub const SHADER_CORES: usize = 15;
/// The registers a command stream has, and how many groups run side by side.
pub const STREAM_REGISTERS: usize = 16;
pub const GROUPS: usize = 17;
/// Whether queues take command streams, from the G310 and G510 on; else they take jobs.
pub const HAS_STREAMS: usize = 18;
/// The memory for tiles for each core.
pub const TILE_BUFFER_BYTES: usize = 19;
