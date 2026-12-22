# eggos-shader-compiler: what it was learned from

All code here is EggOS's own. These sources were read for how things work:

- Norman Ramsey, "Beyond Relooper: Recursive Translation of Unstructured Control Flow to
  Structured Control Flow" (ICFP 2022): the method of `src/structure.rs`.
- The Khronos SPIR-V specification, its GLSL.std.450 extended instruction set, and the numbers of
  instructions, decorations and built-ins in the published SPIR-V grammar files: `src/spirv/`.
- The Vulkan specification: what a shader's built-in values, texture coordinates and memory
  accesses mean.
