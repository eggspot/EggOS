//! Reads LLVM bitcode, what Direct3D 12's and Metal's compilers put into their files: types,
//! constants, metadata and functions of basic blocks, as a front end needs them.

pub(crate) mod lower;
mod module;
mod stream;

#[cfg(test)]
pub(crate) mod writer;

pub use module::{
    BinaryOperation, Constant, Function, Global, Instruction, Marks, Metadata, Module, Step, Type,
    Variable,
};

/// The bitcode breaks a rule of its format, or is larger than any sensible shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed;
