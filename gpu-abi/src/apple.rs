//! What the kernel tells of an Apple GPU, by the place in [`crate::Info::facts`].

/// The generation, 13 for an M1 and 14 for an M2, the variant's letter, and the revision.
pub const GENERATION: usize = 0;
pub const VARIANT: usize = 1;
pub const REVISION: usize = 2;
/// Dies, clusters in each, cores in each cluster, and fragment pipes in all.
pub const DIES: usize = 3;
pub const CLUSTERS: usize = 4;
pub const CORES_PER_CLUSTER: usize = 5;
pub const PIPES: usize = 6;
/// The most tiles that a frame may be divided into, and the vertices of a buffer of them.
pub const MOST_TILES: usize = 7;
/// Where shaders have to be: the high half of their addresses.
pub const SHADER_BASE_HIGH: usize = 8;
/// Which cores work in each cluster.
pub const CORE_MASKS: usize = 16;
