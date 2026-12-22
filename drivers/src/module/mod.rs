//! Loadable driver modules (#192): drivers most machines lack are built as relocatable objects
//! beside the kernel, listed with their hashes and the devices they take in the kernel's index,
//! and linked into the kernel's module area the first time a device needs one.

pub mod abi;
pub mod connector;
pub mod image;
pub mod index;
