//! What GLSL and HLSL share: tokens, the preprocessor, one parser with a switch for the
//! language, types and their places in memory, and the writer that turns a parsed program into
//! instructions for the SPIR-V front end.
//!
//! The instructions keep to SPIR-V's numbers and meaning, but not to its rules about types:
//! our reader sees every value as its scalars in order, so a matrix may be added to another.

pub(crate) mod access;
pub(crate) mod assemble;
pub(crate) mod compile;
pub(crate) mod expression;
pub(crate) mod image;
pub(crate) mod parse;
pub mod preprocess;
pub(crate) mod statement;
pub mod token;
pub(crate) mod tree;
pub mod types;
pub(crate) mod value;

#[cfg(test)]
mod tests;

use alloc::string::String;

/// The language a source is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Glsl,
    Hlsl,
}

/// Where in the source something is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Place {
    /// The file, counted in the order they were opened.
    pub file: u16,
    pub line: u32,
}

/// What is wrong with a source, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub place: Place,
    pub text: String,
}

/// What reading or compiling a part of a source gives.
pub type Result<T> = core::result::Result<T, Fault>;

/// A fault at `place` as the error of any result.
pub(crate) fn fault<T>(place: Place, text: impl Into<String>) -> Result<T> {
    Err(Fault {
        place,
        text: text.into(),
    })
}
