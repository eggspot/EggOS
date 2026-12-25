//! What the kernel tells of an NVIDIA GPU, by the place in [`crate::Info::facts`].

/// `BOOT_0`'s chip: 0x162 for a TU102, 0x172 for a GA102, 0x192 for an AD102.
pub const CHIP: usize = 0;
/// The classes of objects a channel can have.
pub const DRAWING_CLASS: usize = 1;
pub const COMPUTE_CLASS: usize = 2;
pub const COPY_CLASS: usize = 3;
pub const CHANNEL_CLASS: usize = 4;
pub const DECODE_CLASS: usize = 5;
pub const ENCODE_CLASS: usize = 6;
/// Graphics processing clusters, texture processing clusters in all, and shader modules in
/// each.
pub const CLUSTERS: usize = 7;
pub const TEXTURE_CLUSTERS: usize = 8;
pub const MODULES_PER_CLUSTER: usize = 9;
/// Warps a module keeps.
pub const WARPS: usize = 10;
/// The bytes of scratch memory each module needs for a byte of a shader's.
pub const SCRATCH_THREADS: usize = 11;
/// The bits of an address, and the kind of page for images of the usual tiles.
pub const ADDRESS_BITS: usize = 12;
pub const IMAGE_KIND: usize = 13;
