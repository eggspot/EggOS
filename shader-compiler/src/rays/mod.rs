//! Ray tracing in software, the same on every GPU: structures of our own that compute shaders
//! build, update and copy ([`build_steps`], [`update_steps`], [`copy_steps`]), ray queries that
//! walk through them ([`lower_ray_queries`]), and whole ray tracing pipelines as one compute
//! shader ([`compile_rays`]).
//!
//! The steps of a build or a copy find what they need in a block of [`BUILD_BLOCK_BYTES`] bytes
//! bound as the descriptor table [`RAY_TABLE`]: the driver writes its [`given`] part and the
//! records of the [`geometry`], runs the first step as one group, and every other after a
//! barrier with the counts of groups at [`left::STEPS`] and 16 bytes further for each. Any number
//! of builds may go side by side, each with its own block. [`structure_sizes`] says how much
//! memory each needs, and [`header`] where a structure says what programs ask about it. The
//! descriptor of a structure is its address.

mod build;
mod copy;
mod memory;
mod pipeline;
mod queries;
mod segments;
#[cfg(test)]
mod tests;
mod walk;

pub use build::{
    BUILD_BLOCK_BYTES, MOST_LEAVES, StructureSizes, VertexFormat, build_steps, geometry, given,
    left, structure_sizes, update_steps,
};
pub use copy::{StructureCopy, copy_steps};
pub use memory::{SERIALISED_HEADER_BYTES, StructureKind, header};
pub use pipeline::{
    CompiledRays, HANDLE_BYTES, LAUNCH_GROUP, RayPipeline, ShaderGroup, compile_rays, launch,
};
pub use queries::lower_ray_queries;

/// The descriptor table that the blocks of builds, copies and launches are bound as.
pub const RAY_TABLE: u8 = crate::steps::TABLE;
