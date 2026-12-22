//! Register access for drivers.
//!
//! Drivers never touch hardware addresses directly; they go through [`RegisterIo`], so one
//! driver works over memory-mapped I/O on every architecture, over x86 port I/O, and against
//! fake registers in host unit tests. Implementations are tiny and `#[inline]`, so after
//! monomorphisation a register access is a single load or store.

/// Access to one device's registers, addressed by byte offset into its register block.
pub trait RegisterIo {
    fn read8(&self, offset: usize) -> u8;
    fn write8(&self, offset: usize, value: u8);
    fn read16(&self, offset: usize) -> u16;
    fn write16(&self, offset: usize, value: u16);
    fn read32(&self, offset: usize) -> u32;
    fn write32(&self, offset: usize, value: u32);

    /// The 64-bit register at `offset`: its low word, then its high one, unless the block
    /// reaches it in one access (D543).
    fn read64(&self, offset: usize) -> u64 {
        u64::from(self.read32(offset)) | u64::from(self.read32(offset + 4)) << 32
    }

    /// Writes the 64-bit register at `offset`: its low word, then its high one, unless the
    /// block writes it in one access.
    fn write64(&self, offset: usize, value: u64) {
        self.write32(offset, value as u32);
        self.write32(offset + 4, (value >> 32) as u32);
    }
}

/// A memory-mapped register block. Every access checks its offset against the block's size and
/// its width's alignment, in release builds too, and panics on a bad one before touching
/// memory: [`RegisterIo`] is a safe trait, so no offset from safe code may reach a volatile
/// access outside the block. The check is a few compares next to a device access that costs
/// hundreds of cycles.
#[derive(Debug)]
pub struct Mmio {
    base: usize,
    size: usize,
}

impl Mmio {
    /// Creates access to the `size`-byte register block at physical/virtual address `base`.
    ///
    /// # Safety
    /// `base..base + size` must be the register block of a device, mapped (or reachable at its
    /// physical address with the MMU off) for as long as the returned value is used, and nothing
    /// else may rely on those registers keeping their state between this value's accesses.
    pub const unsafe fn new(base: usize, size: usize) -> Self {
        Self { base, size }
    }

    #[inline]
    fn checked_address(&self, offset: usize, width: usize) -> usize {
        assert!(
            offset
                .checked_add(width)
                .is_some_and(|end| end <= self.size),
            "register offset {offset:#x} (+{width}) outside block of {:#x} bytes",
            self.size
        );
        assert!(
            offset.is_multiple_of(width),
            "unaligned register offset {offset:#x}"
        );
        self.base + offset
    }
}

impl<T: RegisterIo + ?Sized> RegisterIo for &T {
    fn read8(&self, offset: usize) -> u8 {
        (**self).read8(offset)
    }
    fn write8(&self, offset: usize, value: u8) {
        (**self).write8(offset, value);
    }
    fn read16(&self, offset: usize) -> u16 {
        (**self).read16(offset)
    }
    fn write16(&self, offset: usize, value: u16) {
        (**self).write16(offset, value);
    }
    fn read32(&self, offset: usize) -> u32 {
        (**self).read32(offset)
    }
    fn write32(&self, offset: usize, value: u32) {
        (**self).write32(offset, value);
    }
    fn read64(&self, offset: usize) -> u64 {
        (**self).read64(offset)
    }
    fn write64(&self, offset: usize, value: u64) {
        (**self).write64(offset, value);
    }
}

impl<T: RegisterIo + ?Sized> RegisterIo for alloc::sync::Arc<T> {
    fn read8(&self, offset: usize) -> u8 {
        (**self).read8(offset)
    }
    fn write8(&self, offset: usize, value: u8) {
        (**self).write8(offset, value);
    }
    fn read16(&self, offset: usize) -> u16 {
        (**self).read16(offset)
    }
    fn write16(&self, offset: usize, value: u16) {
        (**self).write16(offset, value);
    }
    fn read32(&self, offset: usize) -> u32 {
        (**self).read32(offset)
    }
    fn write32(&self, offset: usize, value: u32) {
        (**self).write32(offset, value);
    }
    fn read64(&self, offset: usize) -> u64 {
        (**self).read64(offset)
    }
    fn write64(&self, offset: usize, value: u64) {
        (**self).write64(offset, value);
    }
}

impl RegisterIo for Mmio {
    #[inline]
    fn read8(&self, offset: usize) -> u8 {
        let address = self.checked_address(offset, 1);
        // SAFETY: `Mmio::new`'s contract makes every in-bounds offset a valid device register, and
        // `checked_address` has checked the bounds.
        unsafe { core::ptr::read_volatile(address as *const u8) }
    }

    #[inline]
    fn write8(&self, offset: usize, value: u8) {
        let address = self.checked_address(offset, 1);
        // SAFETY: as in `read8`.
        unsafe { core::ptr::write_volatile(address as *mut u8, value) }
    }

    #[inline]
    fn read16(&self, offset: usize) -> u16 {
        let address = self.checked_address(offset, 2);
        // SAFETY: `Mmio::new`'s contract makes every in-bounds offset a valid device register,
        // and `checked_address` has checked bounds and 2-byte alignment.
        u16::from_le(unsafe { core::ptr::read_volatile(address as *const u16) })
    }

    #[inline]
    fn write16(&self, offset: usize, value: u16) {
        let address = self.checked_address(offset, 2);
        // SAFETY: as in `read16`.
        unsafe { core::ptr::write_volatile(address as *mut u16, value.to_le()) }
    }

    #[inline]
    fn read32(&self, offset: usize) -> u32 {
        let address = self.checked_address(offset, 4);
        // SAFETY: `Mmio::new`'s contract makes every in-bounds offset a valid device register,
        // and `checked_address` has checked bounds and 4-byte alignment.
        u32::from_le(unsafe { core::ptr::read_volatile(address as *const u32) })
    }

    #[inline]
    fn write32(&self, offset: usize, value: u32) {
        let address = self.checked_address(offset, 4);
        // SAFETY: as in `read32`.
        unsafe { core::ptr::write_volatile(address as *mut u32, value.to_le()) }
    }

    #[inline]
    fn read64(&self, offset: usize) -> u64 {
        let address = self.checked_address(offset, 8);
        // SAFETY: `Mmio::new`'s contract makes every in-bounds offset a valid device register,
        // and `checked_address` has checked bounds and 8-byte alignment.
        u64::from_le(unsafe { core::ptr::read_volatile(address as *const u64) })
    }

    #[inline]
    fn write64(&self, offset: usize, value: u64) {
        let address = self.checked_address(offset, 8);
        // SAFETY: as in `read64`.
        unsafe { core::ptr::write_volatile(address as *mut u64, value.to_le()) }
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::RegisterIo;
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Access {
        Read(usize),
        Write(usize, u32),
    }

    #[derive(Debug, Default)]
    pub struct FakeRegs {
        pub scripted_reads_then_zero: RefCell<HashMap<usize, VecDeque<u32>>>,
        pub log: RefCell<Vec<Access>>,
    }

    impl FakeRegs {
        pub fn script_reads(&self, offset: usize, values: &[u32]) {
            self.scripted_reads_then_zero
                .borrow_mut()
                .entry(offset)
                .or_default()
                .extend(values);
        }

        pub fn writes(&self) -> Vec<(usize, u32)> {
            self.log
                .borrow()
                .iter()
                .filter_map(|a| match *a {
                    Access::Write(o, v) => Some((o, v)),
                    Access::Read(_) => None,
                })
                .collect()
        }

        pub fn reads_of(&self, offset: usize) -> usize {
            self.log
                .borrow()
                .iter()
                .filter(|a| **a == Access::Read(offset))
                .count()
        }

        fn read(&self, offset: usize) -> u32 {
            self.log.borrow_mut().push(Access::Read(offset));
            self.scripted_reads_then_zero
                .borrow_mut()
                .get_mut(&offset)
                .and_then(VecDeque::pop_front)
                .unwrap_or(0)
        }

        fn write(&self, offset: usize, value: u32) {
            self.log.borrow_mut().push(Access::Write(offset, value));
        }
    }

    impl RegisterIo for FakeRegs {
        fn read8(&self, offset: usize) -> u8 {
            self.read(offset) as u8
        }
        fn write8(&self, offset: usize, value: u8) {
            self.write(offset, value.into());
        }
        fn read16(&self, offset: usize) -> u16 {
            self.read(offset) as u16
        }
        fn write16(&self, offset: usize, value: u16) {
            self.write(offset, value.into());
        }
        fn read32(&self, offset: usize) -> u32 {
            self.read(offset)
        }
        fn write32(&self, offset: usize, value: u32) {
            self.write(offset, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mmio_reads_and_writes_memory_at_offsets() {
        let mut block = [0u32; 4];
        // SAFETY: `block` is a live, aligned 16-byte buffer standing in for a register block,
        // and is only accessed through `regs` until `regs` is dropped.
        let regs = unsafe { Mmio::new(block.as_mut_ptr() as usize, 16) };
        regs.write32(8, 0xdead_beef);
        regs.write8(4, 0x5a);
        regs.write16(12, 0x1234);
        assert_eq!(regs.read32(8), 0xdead_beef);
        assert_eq!(regs.read8(4), 0x5a);
        assert_eq!(regs.read16(12), 0x1234);
        assert_eq!(block[2], 0xdead_beef);
    }

    #[test]
    #[should_panic(expected = "outside block")]
    fn mmio_rejects_out_of_bounds_offset() {
        let mut block = [0u32; 1];
        // SAFETY: as above; the out-of-bounds access is caught before any memory is touched.
        let regs = unsafe { Mmio::new(block.as_mut_ptr() as usize, 4) };
        regs.read32(4);
    }

    #[test]
    #[should_panic(expected = "unaligned")]
    fn mmio_rejects_unaligned_offset() {
        let mut block = [0u32; 2];
        // SAFETY: as above; the unaligned access is caught before any memory is touched.
        let regs = unsafe { Mmio::new(block.as_mut_ptr() as usize, 8) };
        regs.read32(2);
    }
}
