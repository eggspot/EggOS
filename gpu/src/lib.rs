//! The one interface to every GPU (#240), in the program's own process: Vulkan, OpenGL, Direct3D
//! and Metal are thin layers above it, and drivers below it write each GPU's own commands into
//! memory the kernel mapped, without a system call for a draw.
//!
//! A [`device::Device`] makes pipelines out of shaders in `eggos-shader-compiler`'s form, and
//! [`recorder::Recorder`]s that write lists of [`command::Command`]s. Both write out what not
//! every GPU has, tessellation and mesh shaders among it, so that a [`driver::Driver`] stays
//! small. Machine code is kept on disk by [`cache`]. [`software`] draws on the processor.
//! [`kernel`] is the calls that drivers of real GPUs make.
//!
//! Buffers are addresses: a descriptor of one is an address, a size and a stride in a table, and
//! a table is memory that the program fills. What stands in a table for an image or a sampler is
//! the driver's own, which [`driver::Driver::write_image_entry`] writes.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod bits;
mod blocks;
mod builtin;
pub mod cache;
pub mod command;
mod copies;
pub mod device;
pub mod driver;
pub mod format;
pub mod image;
pub mod kernel;
pub mod pipeline;
pub mod rays;
pub mod recorder;
mod scratch;
pub mod software;
pub mod system;
#[cfg(test)]
mod testing;
pub mod texel;
