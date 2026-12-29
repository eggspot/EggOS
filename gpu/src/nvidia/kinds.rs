//! The same memory at several addresses. How the bytes of a tile lie is a matter of the pages'
//! kind, so an image in tiles is seen through addresses of its own, made when the first image of
//! that kind is.

use super::formats::{KINDS, ROWS};
use crate::driver::{GpuError, Memory};
use crate::kernel::Kernel;
use crate::system::Lock;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_gpu_abi::access;

const SPARSE_PAGE: u64 = 64 << 10;

/// What lies at a part of a range: the memory, and from where in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Part {
    bytes: u64,
    handle: u32,
    from: u64,
}

#[derive(Debug)]
struct Range {
    bytes: u64,
    /// By how far they are from the start.
    parts: BTreeMap<u64, Part>,
    is_sparse: bool,
    others: [Option<u64>; KINDS],
}

impl Range {
    /// Cuts a hole into what is there.
    fn cut(&mut self, start: u64, bytes: u64) {
        let end = start + bytes;
        let touched: Vec<(u64, Part)> = self
            .parts
            .range(..end)
            .filter(|(at, part)| **at + part.bytes > start)
            .map(|(at, part)| (*at, *part))
            .collect();
        for (at, part) in touched {
            self.parts.remove(&at);
            if at < start {
                let bytes = start - at;
                self.parts.insert(at, Part { bytes, ..part });
            }
            if at + part.bytes > end {
                let gone = end - at;
                let left = Part {
                    bytes: part.bytes - gone,
                    from: part.from + gone,
                    ..part
                };
                self.parts.insert(end, left);
            }
        }
    }
}

const fn access_of(kind: usize) -> u32 {
    access::READ | access::WRITE | (kind as u32) << access::KIND_SHIFT
}

/// The memory of a program, by where buffers find it.
#[derive(Debug)]
pub(super) struct Kinds {
    kernel: Arc<Kernel>,
    ranges: Lock<BTreeMap<u64, Range>>,
}

impl Kinds {
    pub(super) fn new(kernel: Arc<Kernel>) -> Self {
        Self {
            kernel,
            ranges: Lock::new(BTreeMap::new()),
        }
    }

    fn add(&self, address: u64, range: Range) {
        self.ranges.with(|ranges| ranges.insert(address, range));
    }

    pub(super) fn add_memory(&self, memory: &Memory) {
        let part = Part {
            bytes: memory.bytes,
            handle: memory.handle,
            from: 0,
        };
        self.add(
            memory.address,
            Range {
                bytes: memory.bytes,
                parts: BTreeMap::from([(0, part)]),
                is_sparse: false,
                others: [None; KINDS],
            },
        );
    }

    /// Takes note of addresses whose memory comes later.
    pub(super) fn add_empty(&self, address: u64, bytes: u64) {
        let bytes = bytes.next_multiple_of(SPARSE_PAGE);
        self.add(
            address,
            Range {
                bytes,
                parts: BTreeMap::new(),
                is_sparse: true,
                others: [None; KINDS],
            },
        );
    }

    /// Has the other addresses follow when memory, or nothing, comes to a part of a range.
    pub(super) fn change(
        &self,
        address: u64,
        bytes: u64,
        memory: Option<(&Memory, u64)>,
    ) -> Result<(), GpuError> {
        const PAGE: u64 = 4096;
        let bytes = bytes.next_multiple_of(PAGE);
        self.ranges.with(|ranges| {
            let found = ranges.range_mut(..=address).next_back();
            let is_inside = |start: u64, range: &Range| address + bytes <= start + range.bytes;
            let Some((&start, range)) = found.filter(|(start, range)| is_inside(**start, range))
            else {
                return Ok(());
            };
            let at = address - start;
            range.cut(at, bytes);
            if let Some((memory, from)) = memory {
                let handle = memory.handle;
                range.parts.insert(
                    at,
                    Part {
                        bytes,
                        handle,
                        from,
                    },
                );
            }
            for (kind, other) in range.others.iter().enumerate() {
                let Some(other) = *other else { continue };
                let access = access_of(kind);
                match memory {
                    Some((memory, from)) => {
                        self.kernel
                            .bind(other + at, bytes, memory.handle, from, access)?;
                    }
                    None => {
                        let nothing = access | access::NOTHING;
                        self.kernel.bind(other + at, bytes, 0, 0, nothing)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// Gives up the other addresses of what is gone.
    pub(super) fn forget(&self, address: u64) {
        let Some(range) = self.ranges.with(|ranges| ranges.remove(&address)) else {
            return;
        };
        for other in range.others.into_iter().flatten() {
            let _ = self.kernel.bind(other, range.bytes, 0, 0, 0);
            self.kernel.release(other, range.bytes);
        }
    }

    /// Where the memory at an address is seen through pages of a kind.
    pub(super) fn seen(&self, address: u64, kind: usize) -> Result<u64, GpuError> {
        if kind == ROWS {
            return Ok(address);
        }
        self.ranges.with(|ranges| {
            let found = ranges.range_mut(..=address).next_back();
            let (&start, range) = found
                .filter(|(start, range)| address < **start + range.bytes)
                .ok_or(GpuError::Invalid("an image outside of all memory"))?;
            let other = match range.others[kind] {
                Some(other) => other,
                None => {
                    let other = self.map(range, kind)?;
                    range.others[kind] = Some(other);
                    other
                }
            };
            Ok(other + (address - start))
        })
    }

    fn map(&self, range: &Range, kind: usize) -> Result<u64, GpuError> {
        const LARGE_PAGE: u64 = 2 << 20;
        let alignment = match range.bytes {
            LARGE_PAGE.. => LARGE_PAGE,
            _ => SPARSE_PAGE,
        };
        let access = access_of(kind);
        let kernel = &self.kernel;
        let other = kernel.reserve(range.bytes, alignment)?;
        let nothing = access | access::NOTHING;
        let empty = match range.is_sparse {
            true => kernel.bind(other, range.bytes, 0, 0, nothing),
            false => Ok(()),
        };
        let bound = empty.and_then(|()| {
            range.parts.iter().try_for_each(|(at, part)| {
                kernel.bind(other + at, part.bytes, part.handle, part.from, access)
            })
        });
        bound.map(|()| other).inspect_err(|_| {
            let _ = kernel.bind(other, range.bytes, 0, 0, 0);
            kernel.release(other, range.bytes);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hole_leaves_what_is_around_it() {
        let part = |bytes, from| Part {
            bytes,
            handle: 7,
            from,
        };
        let mut range = Range {
            bytes: 100,
            parts: BTreeMap::from([(0, part(40, 0)), (50, part(50, 1000))]),
            is_sparse: true,
            others: [None; KINDS],
        };
        range.cut(30, 40);
        let left = BTreeMap::from([(0, part(30, 0)), (70, part(30, 1020))]);
        assert_eq!(range.parts, left);
        range.cut(80, 10);
        assert_eq!(range.parts[&70], part(10, 1020));
        assert_eq!(range.parts[&90], part(10, 1040));
    }
}
