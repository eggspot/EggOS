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
- Intel's GPUs (`src/intel/`): Intel's Programmer's Reference Manuals and Mesa's `src/intel/` (MIT
  licence): the places of fields in commands and states (`genxml/*.xml`), what a list has to set at
  its start and in which order (`vulkan/`), how levels, layers, samples and tiles are placed
  (`isl/`), the numbers of formats and since when each can be used (`isl/isl_format.c`), and how
  the shared cache is divided (`common/`). The code, its structure and its names are our own.
- NVIDIA's GPUs (`src/nvidia/`): NVIDIA's class headers (`clc597.h`, `clc5c0.h`, `clc7c0.h`,
  `clc5b5.h`, `clc46f.h`, their `tex` and `qmd` files, MIT licence) for the numbers and fields of
  methods, texture headers and what describes a dispatch; Mesa's `src/nouveau/` (MIT licence) for what
  a list has to set at its start and in which order (`vulkan/`), how levels, layers, samples and tiles
  are placed and which formats there are (`nil/`), and how the instructions of the unit that runs
  macros are encoded (`mme/`). The code, its structure and its names are our own.
