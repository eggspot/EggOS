//! The memory a USB controller and its driver share, read and written so that a controller
//! that does not see the CPU's caches is served as well (#239): each write goes on to memory
//! and each read comes from it. For coherent memory these are plain accesses.

use crate::dma::DmaMemory;
use crate::storage;

pub(super) fn read32<M: DmaMemory>(memory: &M, at: usize) -> u32 {
    memory.prepare_for_cpu(at, 4);
    storage::read32(memory, at)
}

pub(super) fn write32<M: DmaMemory>(memory: &M, at: usize, value: u32) {
    storage::write32(memory, at, value);
    memory.prepare_for_device(at, 4);
}

pub(super) fn write64<M: DmaMemory>(memory: &M, at: usize, value: u64) {
    storage::write64(memory, at, value);
    memory.prepare_for_device(at, 8);
}

pub(super) fn zero<M: DmaMemory>(memory: &M, at: usize, length: usize) {
    storage::zero(memory, at, length);
    memory.prepare_for_device(at, length);
}

pub(super) fn copy_in<M: DmaMemory>(memory: &M, at: usize, bytes: &[u8]) {
    storage::copy_in(memory, at, bytes);
    memory.prepare_for_device(at, bytes.len());
}

pub(super) fn copy_out<M: DmaMemory>(memory: &M, at: usize, bytes: &mut [u8]) {
    memory.prepare_for_cpu(at, bytes.len());
    storage::copy_out(memory, at, bytes);
}
