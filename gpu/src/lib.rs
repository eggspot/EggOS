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
//! Buffers are addresses, and a table is memory that the program fills. What stands in a table is
//! the driver's own, which [`driver::Driver::write_buffer_entry`] and its neighbours write: 16
//! bytes for a buffer, and as many as [`driver::Facts`] says for an image or a sampler.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod amd;
mod bits;
mod blocks;
mod bound;
mod builtin;
pub mod cache;
mod clears;
pub mod command;
mod copies;
pub mod device;
pub mod driver;
#[cfg(test)]
mod fake_kernel;
pub mod format;
pub mod image;
pub mod intel;
pub mod kernel;
mod moves;
mod near;
pub mod nvidia;
pub mod pipeline;
mod pool;
pub mod rays;
pub mod recorder;
mod samples;
mod scratch;
pub mod software;
mod spill;
mod stored;
pub mod system;
#[cfg(test)]
mod testing;
pub mod texel;
mod words;
