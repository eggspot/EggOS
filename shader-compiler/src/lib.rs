//! The shader compiler (#240): every shader language a program brings goes into one form of
//! ours ([`ir`]), is made smaller by [`passes`], which also spell out what a machine can't do,
//! and leaves as a GPU's own machine code ([`adreno`], [`amd`], [`apple`], [`intel`], [`mali`],
//! [`nvidia`]), or as SPIR-V for a virtual GPU ([`spirv::write`]). Before that, [`geometry`] writes
//! what no GPU's own hardware is asked for as compute shaders, and [`rays`] does so for ray
//! tracing. [`evaluate`] runs the form on the CPU: the software device's base, and the proof in
//! tests that a front end and a pass kept a shader's meaning.
//!
//! A front end of compiled shaders ([`spirv`], [`dxbc`], [`dxso`], [`dxil`]) writes what it reads
//! through a [`builder::Builder`], registers and variables as local arrays, and control flow with
//! [`structure`] when its language has jumps; then [`passes::optimise`] makes values of them.
//! Those of source code ([`glsl`], [`hlsl`]) share [`source`] and write SPIR-V instructions for
//! the [`spirv`] front end.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod adreno;
pub mod amd;
pub mod apple;
pub mod attributes;
pub mod bitcode;
pub mod builder;
pub mod check;
pub mod dxbc;
pub mod dxil;
pub mod dxso;
pub mod evaluate;
pub mod fold;
pub mod formulas;
pub mod geometry;
pub mod glsl;
pub mod hlsl;
pub mod intel;
pub mod ir;
mod machine;
pub mod mali;
pub mod nvidia;
pub mod passes;
pub mod rays;
pub mod source;
pub mod spirv;
mod steps;
pub mod structure;
