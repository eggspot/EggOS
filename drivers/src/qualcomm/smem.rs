//! Qualcomm's shared memory (SMEM, #230): the region the boot firmware sets aside for the
//! processors of a Snapdragon to share. Its last 4 KiB hold the partition table; each
//! partition belongs to two hosts (the application processor is host 0) and holds items
//! growing up from its header (uncached) and down from its end (cached), each behind a header
//! with a canary. Items are allocated under one of the TCSR hardware mutexes, which a
//! processor holds once the mutex reads back its own number.
//!
//! Older Snapdragons (the MSM8916, MSM8974 and MSM8996) keep the items they share with every
//! processor, the SMD channels to the RPM among them, in the global heap (#234): a table of
//! contents of 512 entries after the header's process-communication words and versions, each
//! entry saying whether the item is allocated and where it sits.

use crate::io::RegisterIo;

/// The application processor's host number.
pub const HOST_APPS: u16 = 0;
/// The hardware mutex that guards SMEM's allocations, as the device trees name it.
pub const DEFAULT_LOCK: usize = 3;

const TABLE_BYTES: usize = 4096;
const TABLE_MAGIC: [u8; 4] = *b"$TOC";
const TABLE_VERSION: u32 = 1;
const TABLE_ENTRIES_AT: usize = 32;
const TABLE_ENTRY_BYTES: usize = 48;
const PARTITION_MAGIC: [u8; 4] = *b"$PRT";
const PARTITION_HEADER_BYTES: usize = 32;
const FREE_UNCACHED: usize = 12;
const FREE_CACHED: usize = 16;
const ENTRY_BYTES: usize = 16;
const CANARY: u16 = 0xa5a5;
const ITEM_ALIGNMENT: usize = 8;

const APPS_LOCK_OWNER: u32 = 1;
const HOST_COMMON: u16 = 0xfffe;
const GLOBAL_TABLE_AT: usize = 208;
const GLOBAL_ENTRY_BYTES: usize = 16;
const GLOBAL_ITEMS: u16 = 512;
const OTHER_REGION_MASK: u32 = 0xffff_fffc;

/// The device tree `compatible` strings of the hardware mutexes, with where the first mutex
/// sits and how far apart they are.
pub const MUTEX_LAYOUTS: [(&[u8], usize, usize); 6] = [
    (b"qcom,tcsr-mutex", 0, 0x1000),
    (b"qcom,sfpb-mutex", 4, 4),
    (b"qcom,apq8084-tcsr-mutex", 0, 0x80),
    (b"qcom,msm8226-tcsr-mutex", 0, 0x80),
    (b"qcom,msm8974-tcsr-mutex", 0, 0x80),
    (b"qcom,msm8994-tcsr-mutex", 0, 0x80),
];

/// The TCSR hardware mutexes.
pub struct HardwareMutex<R: RegisterIo> {
    pub regs: R,
    pub first: usize,
    pub stride: usize,
}

impl<R: RegisterIo> HardwareMutex<R> {
    fn place(&self, lock: usize) -> usize {
        self.first + lock * self.stride
    }

    /// Takes mutex `lock`: whether it was taken before `keep_waiting` gave up.
    pub fn lock(&self, lock: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        loop {
            self.regs.write32(self.place(lock), APPS_LOCK_OWNER);
            if self.regs.read32(self.place(lock)) == APPS_LOCK_OWNER {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
        }
    }

    /// Gives mutex `lock` back.
    pub fn unlock(&self, lock: usize) {
        self.regs.write32(self.place(lock), 0);
    }

    /// Frees mutex `lock` when host `host` holds it, as a crashed processor may have left it
    /// (#235): whether it was that host's.
    pub fn bust(&self, lock: usize, host: u16) -> bool {
        let owner = u32::from(host) + 1;
        if self.regs.read32(self.place(lock)) != owner {
            return false;
        }
        self.regs.write32(self.place(lock), 0);
        true
    }
}

/// A partition: where it starts in the region, how long it is and the cache line its cached
/// items are aligned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Partition {
    pub start: usize,
    pub bytes: usize,
    pub cacheline: usize,
}

/// An item: where its data starts in the region and how many bytes it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    pub at: usize,
    pub bytes: usize,
}

/// Why an item could not be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmemError {
    /// An item header's canary is wrong: the partition is damaged.
    Damaged,
    /// The partition has no room for the item.
    Full,
}

/// The shared memory region, `bytes` long.
pub struct Smem<R: RegisterIo> {
    pub memory: R,
    pub bytes: usize,
}

impl<R: RegisterIo> Smem<R> {
    fn table(&self) -> Option<usize> {
        let at = self.bytes.checked_sub(TABLE_BYTES)?;
        (self.magic_at(at, TABLE_MAGIC) && self.memory.read32(at + 4) == TABLE_VERSION)
            .then_some(at)
    }

    fn magic_at(&self, at: usize, magic: [u8; 4]) -> bool {
        (0..4).all(|index| self.memory.read8(at + index) == magic[index])
    }

    /// The partition the application processor shares with host `remote`.
    pub fn partition(&self, remote: u16) -> Option<Partition> {
        let table = self.table()?;
        let count = self.memory.read32(table + 8) as usize;
        (0..count).find_map(|index| {
            let entry = table + TABLE_ENTRIES_AT + index * TABLE_ENTRY_BYTES;
            let start = self.memory.read32(entry) as usize;
            let bytes = self.memory.read32(entry + 4) as usize;
            let hosts = [
                self.memory.read16(entry + 12),
                self.memory.read16(entry + 14),
            ];
            let ours = hosts == [HOST_APPS, remote] || hosts == [remote, HOST_APPS];
            if !ours || start == 0 || bytes == 0 || start + bytes > self.bytes {
                return None;
            }
            let header_hosts = [self.memory.read16(start + 4), self.memory.read16(start + 6)];
            let valid = self.magic_at(start, PARTITION_MAGIC)
                && header_hosts == hosts
                && self.memory.read32(start + 8) as usize == bytes
                && self.memory.read32(start + FREE_UNCACHED) as usize <= bytes;
            valid.then_some(Partition {
                start,
                bytes,
                cacheline: (self.memory.read32(entry + 16) as usize).max(1),
            })
        })
    }

    /// Item `item` shared with host `remote`: in the partition of the two where the boot
    /// firmware made one and the item is there, else among the global items (#238).
    pub fn shared_item(&self, remote: Option<u16>, item: u16) -> Option<Item> {
        remote
            .and_then(|remote| self.partition(remote))
            .and_then(|partition| self.get(&partition, item).ok().flatten())
            .or_else(|| self.global(item))
    }

    fn common_partition(&self) -> Option<Partition> {
        let table = self.table()?;
        let count = self.memory.read32(table + 8) as usize;
        (0..count).find_map(|index| {
            let entry = table + TABLE_ENTRIES_AT + index * TABLE_ENTRY_BYTES;
            let start = self.memory.read32(entry) as usize;
            let bytes = self.memory.read32(entry + 4) as usize;
            let hosts = [
                self.memory.read16(entry + 12),
                self.memory.read16(entry + 14),
            ];
            let usable = hosts == [HOST_COMMON, HOST_COMMON]
                && start != 0
                && start + bytes <= self.bytes
                && self.magic_at(start, PARTITION_MAGIC);
            usable.then_some(Partition {
                start,
                bytes,
                cacheline: (self.memory.read32(entry + 16) as usize).max(1),
            })
        })
    }

    /// Global item `item`, shared with every processor: in the common partition where the
    /// region has one, else in the global heap.
    pub fn global(&self, item: u16) -> Option<Item> {
        if let Some(partition) = self.common_partition() {
            return self.get(&partition, item).ok().flatten();
        }
        if item >= GLOBAL_ITEMS {
            return None;
        }
        let entry = GLOBAL_TABLE_AT + usize::from(item) * GLOBAL_ENTRY_BYTES;
        if self.memory.read32(entry) == 0 || self.memory.read32(entry + 12) & OTHER_REGION_MASK != 0
        {
            return None;
        }
        let at = self.memory.read32(entry + 4) as usize;
        let bytes = self.memory.read32(entry + 8) as usize;
        (at + bytes <= self.bytes).then_some(Item { at, bytes })
    }

    fn entry(&self, at: usize) -> Result<(u16, usize, usize, usize), SmemError> {
        if self.memory.read16(at) != CANARY {
            return Err(SmemError::Damaged);
        }
        Ok((
            self.memory.read16(at + 2),
            self.memory.read32(at + 4) as usize,
            usize::from(self.memory.read16(at + 8)),
            usize::from(self.memory.read16(at + 10)),
        ))
    }

    fn uncached_end(&self, partition: &Partition) -> usize {
        partition.start + self.memory.read32(partition.start + FREE_UNCACHED) as usize
    }

    fn cached_end(&self, partition: &Partition) -> usize {
        partition.start + self.memory.read32(partition.start + FREE_CACHED) as usize
    }

    /// Item `item` of `partition`, when it was allocated.
    pub fn get(&self, partition: &Partition, item: u16) -> Result<Option<Item>, SmemError> {
        let mut at = partition.start + PARTITION_HEADER_BYTES;
        let end = self.uncached_end(partition);
        while at < end {
            let (number, size, padding_data, padding_header) = self.entry(at)?;
            if number == item {
                return Ok(Some(Item {
                    at: at + ENTRY_BYTES + padding_header,
                    bytes: size.checked_sub(padding_data).ok_or(SmemError::Damaged)?,
                }));
            }
            at += ENTRY_BYTES + padding_header + size;
        }
        let header = ENTRY_BYTES.next_multiple_of(partition.cacheline);
        let partition_end = partition.start + partition.bytes;
        let mut at = partition_end
            .checked_sub(header)
            .ok_or(SmemError::Damaged)?;
        let end = self.cached_end(partition);
        while at > end {
            let (number, size, padding_data, _) = self.entry(at)?;
            let data = at.checked_sub(size).ok_or(SmemError::Damaged)?;
            if number == item {
                return Ok(Some(Item {
                    at: data,
                    bytes: size.checked_sub(padding_data).ok_or(SmemError::Damaged)?,
                }));
            }
            at = data.checked_sub(header).ok_or(SmemError::Damaged)?;
        }
        Ok(None)
    }

    /// Allocates item `item` of `bytes` bytes in `partition`'s uncached half, or finds it when
    /// it already is. The caller holds SMEM's hardware mutex.
    pub fn allocate(
        &self,
        partition: &Partition,
        item: u16,
        bytes: usize,
    ) -> Result<Item, SmemError> {
        if let Some(found) = self.get(partition, item)? {
            return Ok(found);
        }
        let at = self.uncached_end(partition);
        let size = bytes.next_multiple_of(ITEM_ALIGNMENT);
        if at + ENTRY_BYTES + size > self.cached_end(partition) {
            return Err(SmemError::Full);
        }
        let size_field = u32::try_from(size).map_err(|_| SmemError::Full)?;
        self.memory.write16(at, CANARY);
        self.memory.write16(at + 2, item);
        self.memory.write32(at + 4, size_field);
        self.memory.write16(at + 8, (size - bytes) as u16);
        self.memory.write16(at + 10, 0);
        self.memory.write32(at + 12, 0);
        let free = self.memory.read32(partition.start + FREE_UNCACHED);
        self.memory.write32(
            partition.start + FREE_UNCACHED,
            free + ENTRY_BYTES as u32 + size_field,
        );
        Ok(Item {
            at: at + ENTRY_BYTES,
            bytes,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::cell::RefCell;

    pub struct Memory(pub RefCell<Vec<u8>>);

    impl RegisterIo for &Memory {
        fn read8(&self, offset: usize) -> u8 {
            self.0.borrow()[offset]
        }
        fn write8(&self, offset: usize, value: u8) {
            self.0.borrow_mut()[offset] = value;
        }
        fn read16(&self, offset: usize) -> u16 {
            u16::from_le_bytes(self.0.borrow()[offset..offset + 2].try_into().unwrap())
        }
        fn write16(&self, offset: usize, value: u16) {
            self.0.borrow_mut()[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        fn read32(&self, offset: usize) -> u32 {
            u32::from_le_bytes(self.0.borrow()[offset..offset + 4].try_into().unwrap())
        }
        fn write32(&self, offset: usize, value: u32) {
            self.0.borrow_mut()[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
    }

    pub const REGION_BYTES: usize = 0x20000;
    pub const PARTITION_START: usize = 0x1000;
    pub const PARTITION_BYTES: usize = 0x10000;

    pub fn region(remote: u16) -> Memory {
        let memory = Memory(RefCell::new(vec![0u8; REGION_BYTES]));
        let io = &memory;
        let table = REGION_BYTES - TABLE_BYTES;
        for (index, byte) in TABLE_MAGIC.iter().enumerate() {
            io.write8(table + index, *byte);
        }
        io.write32(table + 4, TABLE_VERSION);
        io.write32(table + 8, 1);
        let entry = table + TABLE_ENTRIES_AT;
        io.write32(entry, PARTITION_START as u32);
        io.write32(entry + 4, PARTITION_BYTES as u32);
        io.write16(entry + 12, HOST_APPS);
        io.write16(entry + 14, remote);
        io.write32(entry + 16, 64);
        for (index, byte) in PARTITION_MAGIC.iter().enumerate() {
            io.write8(PARTITION_START + index, *byte);
        }
        io.write16(PARTITION_START + 4, HOST_APPS);
        io.write16(PARTITION_START + 6, remote);
        io.write32(PARTITION_START + 8, PARTITION_BYTES as u32);
        io.write32(
            PARTITION_START + FREE_UNCACHED,
            PARTITION_HEADER_BYTES as u32,
        );
        io.write32(PARTITION_START + FREE_CACHED, PARTITION_BYTES as u32);
        memory
    }

    #[test]
    fn a_global_heap_item_is_found_from_its_table_entry() {
        let memory = Memory(RefCell::new(vec![0u8; 0x4000]));
        let entry = GLOBAL_TABLE_AT + 13 * GLOBAL_ENTRY_BYTES;
        (&memory).write32(entry, 1);
        (&memory).write32(entry + 4, 0x2000);
        (&memory).write32(entry + 8, 0x800);
        let smem = Smem {
            memory: &memory,
            bytes: 0x4000,
        };
        assert_eq!(
            smem.global(13),
            Some(Item {
                at: 0x2000,
                bytes: 0x800
            })
        );
        assert_eq!(smem.global(14), None);
    }

    #[test]
    fn items_are_allocated_upwards_and_found_again() {
        let memory = region(2);
        let smem = Smem {
            memory: &memory,
            bytes: REGION_BYTES,
        };
        assert_eq!(smem.partition(5), None);
        let partition = smem.partition(2).unwrap();
        let descriptor = smem.allocate(&partition, 478, 32).unwrap();
        assert_eq!(descriptor.at, PARTITION_START + 32 + 16);
        let fifo = smem.allocate(&partition, 479, 13).unwrap();
        assert_eq!(fifo.at, descriptor.at + 32 + 16);
        assert_eq!(smem.get(&partition, 479), Ok(Some(fifo)));
        assert_eq!(smem.get(&partition, 480), Ok(None));
        assert_eq!(smem.allocate(&partition, 478, 32), Ok(descriptor));
        memory.0.borrow_mut()[PARTITION_START + 32] = 0;
        assert_eq!(smem.get(&partition, 479), Err(SmemError::Damaged));
    }

    #[test]
    fn a_shared_item_comes_from_the_hosts_partition_before_the_global_heap() {
        let memory = region(2);
        let global = GLOBAL_TABLE_AT + 13 * GLOBAL_ENTRY_BYTES;
        (&memory).write32(global, 1);
        (&memory).write32(global + 4, 0x800);
        (&memory).write32(global + 8, 0x40);
        let smem = Smem {
            memory: &memory,
            bytes: REGION_BYTES,
        };
        let heap = Item {
            at: 0x800,
            bytes: 0x40,
        };
        assert_eq!(smem.shared_item(None, 13), Some(heap));
        assert_eq!(smem.shared_item(Some(2), 13), Some(heap));
        let partition = smem.partition(2).unwrap();
        let ours = smem.allocate(&partition, 13, 32).unwrap();
        assert_eq!(smem.shared_item(Some(2), 13), Some(ours));
        assert_eq!(smem.shared_item(None, 13), Some(heap));
    }

    #[test]
    fn a_cached_item_is_found_below_its_header() {
        let memory = region(2);
        let smem = Smem {
            memory: &memory,
            bytes: REGION_BYTES,
        };
        let partition = smem.partition(2).unwrap();
        let header = PARTITION_START + PARTITION_BYTES - 64;
        smem.memory.write16(header, CANARY);
        smem.memory.write16(header + 2, 480);
        smem.memory.write32(header + 4, 0x100);
        smem.memory.write32(
            PARTITION_START + FREE_CACHED,
            (header - 0x100 - PARTITION_START) as u32,
        );
        let found = smem.get(&partition, 480).unwrap().unwrap();
        assert_eq!(found.at, header - 0x100);
        assert_eq!(found.bytes, 0x100);
    }
}
