//! Shared memory point-to-point state (SMP2P, #235): a few named 32-bit words each side
//! publishes in SMEM for the other, the way a remote processor's firmware says it crashed, is
//! ready, has taken over its power votes or has stopped, and the way the application processor
//! asks it to stop. Each direction is one SMEM item, written only by its owner: a header (magic
//! `$SMP`, version, features, both hosts, the entries' count) then up to 16 entries of a
//! 16-byte name and a value. After changing its item a side rings the other's doorbell.

use super::glink::Doorbell;
use super::smem::{Item, Partition, Smem, SmemError};
use crate::io::RegisterIo;

/// The entry the application processor publishes to a remote processor.
pub const MASTER_KERNEL: &[u8] = b"master-kernel";
/// The entry a remote processor publishes back.
pub const SLAVE_KERNEL: &[u8] = b"slave-kernel";

/// The bits of a Q6 remote processor's `slave-kernel` entry.
pub mod q6 {
    /// The firmware crashed.
    pub const FATAL: u32 = 1 << 0;
    /// The firmware is running.
    pub const READY: u32 = 1 << 1;
    /// The firmware has taken over the power votes made for it.
    pub const HANDOVER: u32 = 1 << 2;
    /// The firmware stopped as asked.
    pub const STOP_ACKNOWLEDGED: u32 = 1 << 3;
    /// The bit of `master-kernel` that asks the firmware to stop.
    pub const STOP: u32 = 1 << 0;
}

const MAGIC: u32 = 0x504d_5324;
const VERSION: u8 = 2;
const FEATURES: u32 = 1;
const ITEM_BYTES: usize = 20 + ENTRIES * ENTRY_BYTES;
const ENTRIES: usize = 16;
const ENTRY_BYTES: usize = 20;
const NAME_BYTES: usize = 16;
const VERSION_AT: usize = 4;
const LOCAL_AT: usize = 8;
const REMOTE_AT: usize = 10;
const TOTAL_AT: usize = 12;
const VALID_AT: usize = 14;
const FLAGS_AT: usize = 16;
const RESTART_DONE: u32 = 1 << 0;
const RESTART_ACKNOWLEDGED: u32 = 1 << 1;
const ENTRIES_AT: usize = 20;

/// Why SMP2P could not be set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Smp2pError {
    Smem(SmemError),
    /// Every entry of our item is taken.
    Full,
}

impl From<SmemError> for Smp2pError {
    fn from(error: SmemError) -> Self {
        Self::Smem(error)
    }
}

/// Our item and the remote's, between hosts `local` and `remote`, ringing `doorbell`.
pub struct Smp2p<R: RegisterIo, D: Doorbell> {
    smem: Smem<R>,
    partition: Partition,
    outbound: Item,
    inbound_item: u16,
    doorbell: D,
    has_acknowledged: bool,
}

fn named(memory: &impl RegisterIo, at: usize, name: &[u8]) -> bool {
    name.len() <= NAME_BYTES
        && name
            .iter()
            .enumerate()
            .all(|(index, &byte)| memory.read8(at + index) == byte)
        && (name.len() == NAME_BYTES || memory.read8(at + name.len()) == 0)
}

impl<R: RegisterIo, D: Doorbell> Smp2p<R, D> {
    /// Allocates and clears our item `outbound_item` in `partition` and publishes its header;
    /// the remote's is item `inbound_item`. The caller holds SMEM's hardware mutex.
    pub fn new(
        smem: Smem<R>,
        partition: Partition,
        (outbound_item, inbound_item): (u16, u16),
        (local, remote): (u16, u16),
        doorbell: D,
    ) -> Result<Self, Smp2pError> {
        let outbound = smem.allocate(&partition, outbound_item, ITEM_BYTES)?;
        let mut smp2p = Self {
            smem,
            partition,
            outbound,
            inbound_item,
            doorbell,
            has_acknowledged: false,
        };
        let memory = &smp2p.smem.memory;
        let at = smp2p.outbound.at;
        for offset in (0..ITEM_BYTES).step_by(4) {
            memory.write32(at + offset, 0);
        }
        memory.write32(at, MAGIC);
        memory.write32(at + VERSION_AT, FEATURES << 8);
        memory.write16(at + LOCAL_AT, local);
        memory.write16(at + REMOTE_AT, remote);
        memory.write16(at + TOTAL_AT, ENTRIES as u16);
        memory.write8(at + VERSION_AT, VERSION);
        smp2p.doorbell.ring();
        Ok(smp2p)
    }

    /// Our entry `name`, added when it is not there yet: its index.
    pub fn entry(&mut self, name: &[u8]) -> Result<usize, Smp2pError> {
        let memory = &self.smem.memory;
        let at = self.outbound.at;
        let valid = usize::from(memory.read16(at + VALID_AT));
        if let Some(index) =
            (0..valid).find(|index| named(memory, at + ENTRIES_AT + index * ENTRY_BYTES, name))
        {
            return Ok(index);
        }
        if valid >= ENTRIES || name.len() > NAME_BYTES {
            return Err(Smp2pError::Full);
        }
        let entry = at + ENTRIES_AT + valid * ENTRY_BYTES;
        for (index, &byte) in name.iter().enumerate() {
            memory.write8(entry + index, byte);
        }
        memory.write32(entry + NAME_BYTES, 0);
        memory.write16(at + VALID_AT, valid as u16 + 1);
        self.doorbell.ring();
        Ok(valid)
    }

    /// Sets the bits of `mask` in our entry `index` to those of `value` and tells the remote.
    pub fn update(&mut self, index: usize, mask: u32, value: u32) {
        let place =
            self.outbound.at + ENTRIES_AT + index.min(ENTRIES - 1) * ENTRY_BYTES + NAME_BYTES;
        let memory = &self.smem.memory;
        let current = memory.read32(place);
        memory.write32(place, current & !mask | value & mask);
        self.doorbell.ring();
    }

    fn inbound_item(&self) -> Option<Item> {
        let item = self.smem.get(&self.partition, self.inbound_item).ok()??;
        let is_published = item.bytes >= ENTRIES_AT && self.smem.memory.read32(item.at) == MAGIC;
        is_published.then_some(item)
    }

    /// Tells the remote that its restart was seen, when both sides speak of restarts and it
    /// reports one not answered yet: each restart turns its bit over, and our answer follows.
    pub fn acknowledge_restart(&mut self) {
        let Some(item) = self.inbound_item() else {
            return;
        };
        let memory = &self.smem.memory;
        let theirs = memory.read32(item.at + VERSION_AT);
        if theirs as u8 != VERSION || theirs >> 8 & FEATURES == 0 {
            return;
        }
        let has_restarted = memory.read32(item.at + FLAGS_AT) & RESTART_DONE != 0;
        if has_restarted == self.has_acknowledged {
            return;
        }
        self.has_acknowledged = has_restarted;
        let at = self.outbound.at + FLAGS_AT;
        let answer = if has_restarted {
            RESTART_ACKNOWLEDGED
        } else {
            0
        };
        memory.write32(at, memory.read32(at) & !RESTART_ACKNOWLEDGED | answer);
        self.doorbell.ring();
    }

    /// The remote's entry `name`, when it published its item and that entry.
    pub fn inbound(&self, name: &[u8]) -> Option<u32> {
        let item = self.inbound_item()?;
        let memory = &self.smem.memory;
        let valid = usize::from(memory.read16(item.at + VALID_AT)).min(ENTRIES);
        (0..valid)
            .map(|index| item.at + ENTRIES_AT + index * ENTRY_BYTES)
            .filter(|&entry| entry + ENTRY_BYTES <= item.at + item.bytes)
            .find(|&entry| named(memory, entry, name))
            .map(|entry| memory.read32(entry + NAME_BYTES))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qualcomm::smem::tests::{Memory, region};

    struct Rings(u32);

    impl Doorbell for &mut Rings {
        fn ring(&mut self) {
            self.0 += 1;
        }
    }

    #[test]
    fn our_entry_is_published_and_the_remote_s_bits_are_read() {
        let memory = region(2);
        let smem = Smem {
            memory: &memory,
            bytes: crate::qualcomm::smem::tests::REGION_BYTES,
        };
        let partition = smem.partition(2).unwrap();
        let remote_item = smem.allocate(&partition, 429, ITEM_BYTES).unwrap();
        let mut rings = Rings(0);
        let mut smp2p = Smp2p::new(smem, partition, (443, 429), (0, 2), &mut rings).unwrap();
        let stop = smp2p.entry(MASTER_KERNEL).unwrap();
        assert_eq!(smp2p.entry(MASTER_KERNEL), Ok(stop));
        smp2p.update(stop, q6::STOP, q6::STOP);
        let ours = smp2p.outbound.at;
        assert_eq!((&memory).read32(ours), MAGIC);
        assert_eq!((&memory).read8(ours + VERSION_AT), VERSION);
        assert_eq!((&memory).read32(ours + ENTRIES_AT + NAME_BYTES), q6::STOP);
        assert_eq!(smp2p.inbound(SLAVE_KERNEL), None);
        let theirs = remote_item.at;
        (&memory).write32(theirs, MAGIC);
        (&memory).write16(theirs + VALID_AT, 1);
        for (index, &byte) in SLAVE_KERNEL.iter().enumerate() {
            (&memory).write8(theirs + ENTRIES_AT + index, byte);
        }
        (&memory).write32(theirs + ENTRIES_AT + NAME_BYTES, q6::READY | q6::HANDOVER);
        assert_eq!(smp2p.inbound(SLAVE_KERNEL), Some(q6::READY | q6::HANDOVER));
        (&memory).write32(theirs + FLAGS_AT, RESTART_DONE);
        smp2p.acknowledge_restart();
        assert_eq!((&memory).read32(ours + FLAGS_AT), 0);
        (&memory).write32(theirs + VERSION_AT, FEATURES << 8 | u32::from(VERSION));
        smp2p.acknowledge_restart();
        assert_eq!((&memory).read32(ours + FLAGS_AT), RESTART_ACKNOWLEDGED);
        (&memory).write32(theirs + FLAGS_AT, 0);
        smp2p.acknowledge_restart();
        assert_eq!((&memory).read32(ours + FLAGS_AT), 0);
        drop(smp2p);
        assert!(rings.0 >= 3);
    }
}
