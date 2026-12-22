//! Qualcomm's shared memory driver (SMD, #234), the channel protocol older Snapdragons (the
//! MSM8916, MSM8974 and MSM8996) speak with their RPM and their audio DSP (#238). The other
//! side lists its channels in one of two allocation tables in SMEM, in the partition the two
//! processors share or among the global items: a name, a channel number and flags holding the
//! edge it talks over and whether it carries packets. Each channel has an info item (the state,
//! the flow-control flags and the head and tail of both directions' rings, byte or word wide)
//! and a FIFO item split in two, our transmit half first. A packet is a 20-byte header whose
//! first word is the payload's length, then the payload; after moving a head or a tail the
//! side that moved it rings the other's doorbell.

use super::glink::Doorbell;
use super::smem::{Item, Smem};
use crate::io::RegisterIo;
use alloc::vec::Vec;

/// The RPM's edge number.
pub const RPM_EDGE: u32 = 15;

/// The edge to one remote processor: its number in the channels' flags, and the remote's SMEM
/// host number when the two may share a partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmdEdge {
    pub number: u32,
    pub remote: Option<u16>,
}

const TABLES: [(u16, u16, u16); 2] = [(13, 14, 338), (266, 138, 202)];
const TABLE_ENTRIES: usize = 64;
const ENTRY_BYTES: usize = 32;
const NAME_BYTES: usize = 20;
const EDGE_MASK: u32 = 0xff;
const PACKET_CHANNEL: u32 = 1 << 9;
const HEADER_BYTES: usize = 20;
const WORD_INFO_BYTES: usize = 88;
const CLOSED: u32 = 0;
const OPENING: u32 = 1;
const OPENED: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flag {
    DataSetReady,
    ClearToSend,
    CarrierDetect,
    Head,
    Tail,
    State,
    BlockReadInterrupt,
}

impl Flag {
    fn index(self) -> usize {
        match self {
            Self::DataSetReady => 0,
            Self::ClearToSend => 1,
            Self::CarrierDetect => 2,
            Self::Head => 4,
            Self::Tail => 5,
            Self::State => 6,
            Self::BlockReadInterrupt => 7,
        }
    }
}

/// Why a channel could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmdError {
    /// The remote lists no such channel, or its items are missing.
    NoChannel,
    /// The remote did not open its end in time.
    NotOpened,
    /// The packet does not fit, or is not whole words on a word-wide channel.
    TooLarge,
    /// The remote has not taken enough of what was sent yet.
    Full,
}

#[derive(Debug, Clone, Copy)]
struct Side {
    at: usize,
}

/// One open channel over SMEM, ringing `doorbell`.
pub struct SmdChannel<R: RegisterIo, D: Doorbell> {
    smem: Smem<R>,
    doorbell: D,
    word: bool,
    transmit: Side,
    receive: Side,
    transmit_fifo: usize,
    receive_fifo: usize,
    fifo_bytes: usize,
}

fn named(memory: &impl RegisterIo, entry: usize, name: &[u8]) -> bool {
    name.len() < NAME_BYTES
        && name
            .iter()
            .enumerate()
            .all(|(index, &byte)| memory.read8(entry + index) == byte)
        && memory.read8(entry + name.len()) == 0
}

/// The info and FIFO items of the channel `name` on `edge` that the remote allocated.
pub fn find_channel<R: RegisterIo>(
    smem: &Smem<R>,
    edge: SmdEdge,
    name: &[u8],
) -> Option<(Item, Item)> {
    TABLES.iter().find_map(|&(table, info_base, fifo_base)| {
        let table = smem.shared_item(edge.remote, table)?;
        (0..TABLE_ENTRIES)
            .map(|index| table.at + index * ENTRY_BYTES)
            .filter(|&entry| entry + ENTRY_BYTES <= table.at + table.bytes)
            .find_map(|entry| {
                let memory = &smem.memory;
                let channel = memory.read32(entry + NAME_BYTES);
                let flags = memory.read32(entry + NAME_BYTES + 4);
                let referenced = memory.read32(entry + NAME_BYTES + 8) != 0;
                let ours = referenced
                    && flags & PACKET_CHANNEL != 0
                    && flags & EDGE_MASK == edge.number
                    && named(memory, entry, name);
                if !ours {
                    return None;
                }
                let channel = u16::try_from(channel).ok()?;
                let info = smem.shared_item(edge.remote, info_base.checked_add(channel)?)?;
                let fifo = smem.shared_item(edge.remote, fifo_base.checked_add(channel)?)?;
                Some((info, fifo))
            })
    })
}

impl<R: RegisterIo, D: Doorbell> SmdChannel<R, D> {
    /// Opens channel `name` on `edge`: finds its items, resets our side, and waits for the
    /// remote to open its end before `keep_waiting` gives up. On failure the shared memory and
    /// the doorbell come back, our end closed.
    pub fn open(
        smem: Smem<R>,
        doorbell: D,
        edge: SmdEdge,
        name: &[u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<Self, (SmdError, Smem<R>, D)> {
        let Some((info, fifo)) = find_channel(&smem, edge, name) else {
            return Err((SmdError::NoChannel, smem, doorbell));
        };
        let word = info.bytes == WORD_INFO_BYTES;
        let side_bytes = info.bytes / 2;
        let fifo_bytes = fifo.bytes / 2;
        if side_bytes == 0 || !fifo_bytes.is_power_of_two() {
            return Err((SmdError::NoChannel, smem, doorbell));
        }
        let mut channel = Self {
            smem,
            doorbell,
            word,
            transmit: Side { at: info.at },
            receive: Side {
                at: info.at + side_bytes,
            },
            transmit_fifo: fifo.at,
            receive_fifo: fifo.at + fifo_bytes,
            fifo_bytes,
        };
        match channel.join_remote(keep_waiting) {
            Ok(()) => Ok(channel),
            Err(error) => {
                channel.set_state(CLOSED);
                Err((error, channel.smem, channel.doorbell))
            }
        }
    }

    fn join_remote(&mut self, keep_waiting: &mut dyn FnMut() -> bool) -> Result<(), SmdError> {
        self.reset();
        self.set_state(OPENING);
        self.wait_for_remote(&[OPENING, OPENED], keep_waiting)?;
        self.set_state(OPENED);
        self.wait_for_remote(&[OPENED], keep_waiting)
    }

    /// Gives the shared memory and the doorbell back after the remote crashed, its end marked
    /// closed so that the next open waits for the restarted remote.
    pub fn into_parts_after_crash(self) -> (Smem<R>, D) {
        self.memory()
            .write32(self.field_at(self.receive, 0), CLOSED);
        (self.smem, self.doorbell)
    }

    fn memory(&self) -> &R {
        &self.smem.memory
    }

    fn field_at(&self, side: Side, word_field: usize) -> usize {
        match self.word {
            true => side.at + 4 * word_field,
            false => match word_field {
                0 => side.at,
                9 => side.at + 12,
                _ => side.at + 16,
            },
        }
    }

    fn state_of(&self, side: Side) -> u32 {
        self.memory().read32(self.field_at(side, 0))
    }

    fn tail_of(&self, side: Side) -> usize {
        self.memory().read32(self.field_at(side, 9)) as usize
    }

    fn head_of(&self, side: Side) -> usize {
        self.memory().read32(self.field_at(side, 10)) as usize
    }

    fn set_tail(&self, side: Side, tail: usize) {
        let at = self.field_at(side, 9);
        self.memory().write32(at, tail as u32);
    }

    fn set_head(&self, side: Side, head: usize) {
        let at = self.field_at(side, 10);
        self.memory().write32(at, head as u32);
    }

    fn set_flag(&self, side: Side, flag: Flag, value: bool) {
        match self.word {
            true => self
                .memory()
                .write32(side.at + 4 + 4 * flag.index(), u32::from(value)),
            false => self
                .memory()
                .write8(side.at + 4 + flag.index(), u8::from(value)),
        }
    }

    fn flag(&self, side: Side, flag: Flag) -> bool {
        match self.word {
            true => self.memory().read32(side.at + 4 + 4 * flag.index()) != 0,
            false => self.memory().read8(side.at + 4 + flag.index()) != 0,
        }
    }

    fn reset(&mut self) {
        let transmit = self.transmit;
        self.memory().write32(self.field_at(transmit, 0), CLOSED);
        for flag in [
            Flag::DataSetReady,
            Flag::ClearToSend,
            Flag::CarrierDetect,
            Flag::Head,
            Flag::Tail,
        ] {
            self.set_flag(transmit, flag, false);
        }
        self.set_flag(transmit, Flag::State, true);
        self.set_flag(transmit, Flag::BlockReadInterrupt, true);
        self.set_head(transmit, 0);
        self.set_tail(self.receive, 0);
        self.doorbell.ring();
    }

    fn set_state(&mut self, state: u32) {
        let transmit = self.transmit;
        let open = state == OPENED;
        for flag in [Flag::DataSetReady, Flag::ClearToSend, Flag::CarrierDetect] {
            self.set_flag(transmit, flag, open);
        }
        self.memory().write32(self.field_at(transmit, 0), state);
        self.set_flag(transmit, Flag::State, true);
        self.doorbell.ring();
    }

    fn wait_for_remote(
        &self,
        states: &[u32],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), SmdError> {
        loop {
            if states.contains(&self.state_of(self.receive)) {
                self.set_flag(self.receive, Flag::State, false);
                return Ok(());
            }
            if !keep_waiting() {
                return Err(SmdError::NotOpened);
            }
            core::hint::spin_loop();
        }
    }

    fn copy_in(&self, at: usize, bytes: &[u8]) -> usize {
        let mask = self.fifo_bytes - 1;
        match self.word {
            true => {
                for (index, chunk) in bytes.chunks(4).enumerate() {
                    let mut word = [0u8; 4];
                    word[..chunk.len()].copy_from_slice(chunk);
                    let place = (at + 4 * index) & mask;
                    self.memory()
                        .write32(self.transmit_fifo + place, u32::from_le_bytes(word));
                }
            }
            false => {
                for (index, &byte) in bytes.iter().enumerate() {
                    self.memory()
                        .write8(self.transmit_fifo + ((at + index) & mask), byte);
                }
            }
        }
        (at + bytes.len()) & mask
    }

    fn copy_out(&self, at: usize, out: &mut [u8]) {
        let mask = self.fifo_bytes - 1;
        match self.word {
            true => {
                for (index, chunk) in out.chunks_mut(4).enumerate() {
                    let place = (at + 4 * index) & mask;
                    let word = self
                        .memory()
                        .read32(self.receive_fifo + place)
                        .to_le_bytes();
                    chunk.copy_from_slice(&word[..chunk.len()]);
                }
            }
            false => {
                for (index, byte) in out.iter_mut().enumerate() {
                    *byte = self
                        .memory()
                        .read8(self.receive_fifo + ((at + index) & mask));
                }
            }
        }
    }

    /// Sends `payload` as one packet.
    pub fn send(&mut self, payload: &[u8]) -> Result<(), SmdError> {
        let whole = HEADER_BYTES + payload.len();
        if whole >= self.fifo_bytes || (self.word && payload.len() % 4 != 0) {
            return Err(SmdError::TooLarge);
        }
        let transmit = self.transmit;
        let mask = self.fifo_bytes - 1;
        let (head, tail) = (self.head_of(transmit), self.tail_of(transmit));
        let room = mask - (head.wrapping_sub(tail) & mask);
        if room < whole {
            return Err(SmdError::Full);
        }
        self.set_flag(transmit, Flag::Tail, false);
        let mut header = [0u8; HEADER_BYTES];
        header[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        let head = self.copy_in(head, &header);
        let head = self.copy_in(head, payload);
        self.set_head(transmit, head);
        self.set_flag(transmit, Flag::Head, true);
        self.doorbell.ring();
        Ok(())
    }

    /// The next whole packet the remote sent, when one is there.
    pub fn receive(&mut self) -> Option<Vec<u8>> {
        let receive = self.receive;
        let mask = self.fifo_bytes - 1;
        let tail = self.tail_of(receive);
        let waiting = self.head_of(receive).wrapping_sub(tail) & mask;
        if waiting < HEADER_BYTES {
            return None;
        }
        let mut length = [0u8; 4];
        self.copy_out(tail, &mut length);
        let length = u32::from_le_bytes(length) as usize;
        if waiting < HEADER_BYTES + length {
            return None;
        }
        let mut packet = alloc::vec![0u8; length];
        self.copy_out((tail + HEADER_BYTES) & mask, &mut packet);
        self.set_tail(receive, (tail + HEADER_BYTES + length) & mask);
        self.set_flag(receive, Flag::Head, false);
        self.set_flag(receive, Flag::Tail, true);
        if !self.flag(receive, Flag::BlockReadInterrupt) {
            self.doorbell.ring();
        }
        Some(packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qualcomm::smem::tests::Memory;
    use alloc::vec;
    use core::cell::RefCell;

    struct Counter(u32);

    impl Doorbell for &mut Counter {
        fn ring(&mut self) {
            self.0 += 1;
        }
    }

    fn global(memory: &Memory, item: u16, at: usize, bytes: usize) {
        let entry = 208 + usize::from(item) * 16;
        let memory = &memory;
        memory.write32(entry, 1);
        memory.write32(entry + 4, at as u32);
        memory.write32(entry + 8, bytes as u32);
    }

    #[test]
    fn the_rpm_channel_opens_then_carries_a_word_packet_each_way() {
        let memory = Memory(RefCell::new(vec![0u8; 0x8000]));
        global(&memory, 13, 0x2400, TABLE_ENTRIES * ENTRY_BYTES);
        let entry = 0x2400 + 2 * ENTRY_BYTES;
        for (index, &byte) in b"rpm_requests".iter().enumerate() {
            (&memory).write8(entry + index, byte);
        }
        (&memory).write32(entry + 20, 5);
        (&memory).write32(entry + 24, PACKET_CHANNEL | RPM_EDGE);
        (&memory).write32(entry + 28, 1);
        global(&memory, 14 + 5, 0x3000, WORD_INFO_BYTES);
        global(&memory, 338 + 5, 0x4000, 0x800);
        (&memory).write32(0x3000 + 44, OPENED);
        let mut rings = Counter(0);
        let smem = Smem {
            memory: &memory,
            bytes: 0x8000,
        };
        let edge = SmdEdge {
            number: RPM_EDGE,
            remote: None,
        };
        let mut channel = SmdChannel::open(smem, &mut rings, edge, b"rpm_requests", &mut || false)
            .unwrap_or_else(|(error, ..)| panic!("{error:?}"));
        assert_eq!((&memory).read32(0x3000), OPENED);
        channel.send(&[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        assert_eq!((&memory).read32(0x4000), 8);
        assert_eq!((&memory).read32(0x4000 + 20), 0x0403_0201);
        assert_eq!((&memory).read32(0x3000 + 40), 28);
        let receive_fifo = 0x4000 + 0x400;
        (&memory).write32(receive_fifo, 4);
        (&memory).write32(receive_fifo + 20, 0xdead_beef);
        (&memory).write32(0x3000 + 44 + 40, 24);
        assert_eq!(channel.receive(), Some(vec![0xef, 0xbe, 0xad, 0xde]));
        assert_eq!((&memory).read32(0x3000 + 44 + 36), 24);
        assert_eq!(channel.receive(), None);
        let (smem, _) = channel.into_parts_after_crash();
        assert_eq!(smem.memory.read32(0x3000 + 44), CLOSED);
        assert!(rings.0 >= 4);
    }
}
