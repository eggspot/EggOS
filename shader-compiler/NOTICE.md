# eggos-shader-compiler: what it was learned from

All code here is EggOS's own. These sources were read for how things work:

- Norman Ramsey, "Beyond Relooper: Recursive Translation of Unstructured Control Flow to
  Structured Control Flow" (ICFP 2022): the method of `src/structure.rs`.
- The Khronos SPIR-V specification, its GLSL.std.450 extended instruction set, and the numbers of
  instructions, decorations and built-ins in the published SPIR-V grammar files: `src/spirv/`.
- The Vulkan specification: what a shader's built-in values, texture coordinates and memory
  accesses mean.
- Microsoft's published `d3d12TokenizedProgramFormat.hpp`, the Direct3D 11.3 functional
  specification and the Windows driver documentation of Direct3D 9 shader tokens: `src/dxbc/` and
  `src/dxso/`.
- The DXIL specification and the numbers of operations, metadata tags and resource kinds in the
  DirectX Shader Compiler's `DxilConstants.h`, `DxilMetadataHelper.h`, `DxilContainer.h`,
  `DxilResourceProperties.h` and `hctdb.py`: `src/dxil/`. Its rules for packing signatures:
  `src/hlsl/signature.rs`.
- LLVM's bitcode format documentation and the numbers of its records in `LLVMBitCodes.h` and
  `BitcodeWriter.cpp`: `src/bitcode/`.
- The OpenGL Shading Language and OpenGL ES Shading Language specifications, the OpenGL
  specification's rules for linking, and the extension texts in the Khronos registry: `src/glsl/`.
- Microsoft's HLSL language reference, its rules for packing constant buffers among them:
  `src/hlsl/`.
- Torbjörn Granlund and Peter Montgomery, "Division by Invariant Integers using Multiplication"
  (PLDI 1994), and the way LLVM's AMDGPU back end divides integers by a float's reciprocal and
  corrects the quotient: `src/passes/lower/integers.rs`.
- The Vulkan specification's appendix on the SPIR-V environment, with the capabilities each
  instruction needs: `src/spirv/write/`.
- AMD's machine-readable descriptions of its instruction sets (Vega to RDNA 4) and its published
  instruction set architecture documents: the numbers, encodings and meanings in `src/amd/`.
- The way Mesa's RADV and ACO set up a shader's registers, share a wave's branches between lanes,
  wait for memory, keep clear of hazards, export from primitive shaders and hand attributes on
  through memory: `src/amd/`. No code or table was copied.
- Intel's programmer's reference manuals for its GPUs (Skylake to Xe2): the instructions, their
  encodings, the messages to the sampler, the memory units and the render targets, and what the
  hardware puts in registers before a thread starts: `src/intel/`.
- The way Mesa's Intel compiler lays out registers, splits instructions, says what each waits for
  from generation 12 on, and brings lanes together again: `src/intel/`. The bytes its assembler
  tests expect for generation 9 are checked against in `src/intel/tests.rs`. No code or table was
  copied.
- NVIDIA's open class and shader header documentation (`cl*97sph.h`, `cl*c0.h`) and the lists of
  instructions and the disassembly it publishes for Turing and later: attribute addresses, the
  header and the words checked against in `src/nvidia/tests.rs`: `src/nvidia/`.
- The way Mesa's NAK encodes NVIDIA's instructions, brings lanes together again, and says how long
  a result takes and what waits for a counter: `src/nvidia/`. No code or table was copied.
- The freedreno project's documentation of Adreno's instruction sets and registers (its XML
  descriptions) and the way Mesa's ir3 compiler waits between instructions, has parted lanes
  meet, computes constants before a draw and shares registers between lanes: `src/adreno/`. The
  words its disassembler's tests know are checked against in `src/adreno/tests.rs`. No code or
  table was copied.
- Arm's published descriptions of the Valhall instruction set and its successors, as Mesa carries
  them, and the way Mesa's Panfrost compilers wait for messages, bring lanes together, name
  uniforms, ask the texture unit, write a vertex to memory and call blend shaders: `src/mali/`.
  The words its assembler's tests know are checked against in `src/mali/tests.rs`. No code or
  table was copied.
- Dougall Johnson's documentation of Apple's G13 instruction set and Mesa's Asahi compiler and
  drivers: the instructions and their encodings, how lanes are masked, how a fragment tests its
  samples, takes its inputs from coefficients and reads and writes the tile's memory, and how
  images lie in memory: `src/apple/`. The bytes the disassembler's tests know are checked against
  in `src/apple/tests.rs`. No code or table was copied.
- The Vulkan, OpenGL and Direct3D 11 specifications: which vertices the primitives of each topology
  have and which of them provokes, how a patch's levels divide it, which primitives a capture
  takes, and what task and mesh shaders hand on: `src/geometry/`.
- Tero Karras, "Maximizing Parallelism in the Construction of BVHs, Octrees, and k-d Trees" (2012),
  Sven Woop, Carsten Benthin and Ingo Wald, "Watertight Ray/Triangle Intersection" (2013), and the
  Vulkan and DirectX Raytracing specifications: how a tree is built on a GPU, how a ray meets a
  triangle without gaps, and what builds, rays, shader tables and serialised structures mean:
  `src/rays/`.
