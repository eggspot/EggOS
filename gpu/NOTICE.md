# Sources learned from

Everything here is our own code. These were read to learn how formats and graphics work:

- The Khronos Data Format Specification and the Vulkan specification: the layouts of formats, BC1 to
  BC7, ETC2, EAC and ASTC blocks with their tables of partitions, anchors and shades, how samplers
  choose and filter texels, and how triangles, lines and points cover samples: `src/format.rs`,
  `src/texel.rs`, `src/blocks/`, `src/software/`. The two- and three-part partition tables of BC7
  and the bit layouts of BC6 blocks are the specification's numbers.
- The shapes of Vulkan 1.3, Direct3D 12 and Metal 3: what the interface in `src/driver.rs`,
  `src/command.rs` and `src/pipeline.rs` has to carry.
- AMD's GPUs (`src/amd/`): the register headers and firmware interface of AMD's `amdgpu` driver in
  Linux (`drivers/gpu/drm/amd/include/asic_reg/gc/`, MIT licence) for the places and fields of
  registers; Mesa's `src/amd/` (MIT licence) for how the packets are laid out (`common/sid.h`), what
  the words of descriptors mean (`common/ac_descriptors.c`), the numbers of formats
  (`registers/*.json`) and how large tiled images are (`addrlib/`); and AMD's published RDNA and Vega
  register references. The code, its structure and its names are our own.
