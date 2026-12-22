//! GLINK over SMEM (#230), the message transport between a Snapdragon's application processor
//! and its coprocessors. Each side writes into a ring in SMEM (ours item 479, the
//! coprocessor's item 480, their heads and tails in descriptor item 478) and rings the other's
//! doorbell: the APCS IPC register on older chips, the IPCC on the SC8280XP and newer. On the
//! rings run GLINK's commands: version negotiation, channels opened by name from both sides,
//! receive intents each side advertises before the other may send, and data that fills one
//! intent, perhaps over several chunks.

use super::smem::{Item, Partition, Smem, SmemError};
use crate::io::RegisterIo;
use alloc::vec;
use alloc::vec::Vec;

/// The SMEM item of the rings' heads and tails.
pub const DESCRIPTOR_ITEM: u16 = 478;
/// The SMEM item of the ring we write.
pub const TX_RING_ITEM: u16 = 479;
/// The SMEM item of the ring the coprocessor writes.
pub const RX_RING_ITEM: u16 = 480;
/// The bytes of the ring we write.
pub const TX_RING_BYTES: usize = 16 * 1024;

const DESCRIPTOR_BYTES: usize = 32;
const TX_TAIL: usize = 0;
const TX_HEAD: usize = 4;
const RX_TAIL: usize = 8;
const RX_HEAD: usize = 12;
const FULL_RESERVE: usize = 8;
const BLOCKED_RESERVE: usize = 8;
const ALIGNMENT: usize = 8;
const COMMAND_BYTES: usize = 8;
const DATA_HEADER_BYTES: usize = 16;

const VERSION: u16 = 0;
const VERSION_ACK: u16 = 1;
const OPEN: u16 = 2;
const CLOSE: u16 = 3;
const OPEN_ACK: u16 = 4;
const INTENT: u16 = 5;
const RX_DONE: u16 = 6;
const RX_INTENT_REQUEST: u16 = 7;
const RX_INTENT_REQUEST_ACK: u16 = 8;
const TX_DATA: u16 = 9;
const CLOSE_ACK: u16 = 11;
const TX_DATA_CONTINUED: u16 = 12;
const READ_NOTIFY: u16 = 13;
const RX_DONE_REUSE: u16 = 14;
const SIGNALS: u16 = 15;

const PROTOCOL_VERSION: u16 = 1;
const INTENT_REUSE: u32 = 1 << 0;
const FIRST_LOCAL_ID: u16 = 1;
const LOCAL_INTENTS: u32 = 5;
const LOCAL_INTENT_BYTES: u32 = 1024;
const LARGEST_MESSAGE: usize = 64 * 1024;

/// Rings the coprocessor's doorbell after a write.
pub trait Doorbell {
    fn ring(&mut self);
}

/// The device tree `compatible` strings of the APCS IPC blocks, with the offset of the IPC
/// register in each.
pub const APCS_LAYOUTS: [(&[u8], usize); 22] = [
    (b"qcom,ipq6018-apcs-apps-global", 8),
    (b"qcom,msm8916-apcs-kpss-global", 8),
    (b"qcom,msm8939-apcs-kpss-global", 8),
    (b"qcom,msm8953-apcs-kpss-global", 8),
    (b"qcom,msm8994-apcs-kpss-global", 8),
    (b"qcom,msm8996-apcs-hmss-global", 16),
    (b"qcom,qcm2290-apcs-hmss-global", 8),
    (b"qcom,sdm845-apss-shared", 12),
    (b"qcom,sdx55-apcs-gcc", 0x1008),
    (b"qcom,msm8976-apcs-kpss-global", 8),
    (b"qcom,msm8998-apcs-hmss-global", 8),
    (b"qcom,qcs404-apcs-apps-global", 8),
    (b"qcom,sdm660-apcs-hmss-global", 8),
    (b"qcom,sm4250-apcs-hmss-global", 8),
    (b"qcom,sm6125-apcs-hmss-global", 8),
    (b"qcom,sm6115-apcs-hmss-global", 8),
    (b"qcom,ipq5332-apcs-apps-global", 8),
    (b"qcom,ipq5424-apcs-apps-global", 8),
    (b"qcom,ipq8074-apcs-apps-global", 8),
    (b"qcom,sc7180-apss-shared", 12),
    (b"qcom,sc8180x-apss-shared", 12),
    (b"qcom,sm8150-apss-shared", 12),
];

/// The `compatible` string of the inter-processor communication controller (IPCC).
pub const IPCC_COMPATIBLE: &[u8] = b"qcom,ipcc";
const IPCC_SEND: usize = 0x0c;
const IPCC_RECEIVED: usize = 0x10;
const IPCC_RECEIVE_ENABLE: usize = 0x14;
const IPCC_RECEIVE_CLEAR: usize = 0x1c;
const IPCC_NOTHING_RECEIVED: u32 = u32::MAX;
const IPCC_CLIENT_SHIFT: u32 = 16;

/// Takes every signal waiting at the IPCC whose registers are `regs`, clearing each: whether
/// one was waiting (#235). Takes no lock, as an interrupt's acknowledgment must.
pub fn take_ipcc_signals(regs: &impl RegisterIo) -> bool {
    let mut any = false;
    loop {
        let received = regs.read32(IPCC_RECEIVED);
        if received == IPCC_NOTHING_RECEIVED {
            return any;
        }
        regs.write32(IPCC_RECEIVE_CLEAR, received);
        any = true;
    }
}

/// Lets signal `signal` of IPCC client `client` raise the IPCC's interrupt here.
pub fn enable_ipcc_signal(regs: &impl RegisterIo, client: u32, signal: u32) {
    regs.write32(
        IPCC_RECEIVE_ENABLE,
        (client << IPCC_CLIENT_SHIFT) | (signal & 0xffff),
    );
}

/// The doorbell a GLINK edge's `mboxes` names.
pub enum Mailbox<R: RegisterIo> {
    /// Bit `bit` of the APCS IPC register at `offset`.
    Apcs { regs: R, offset: usize, bit: u32 },
    /// Signal `signal` of IPCC client `client`.
    Ipcc { regs: R, client: u32, signal: u32 },
}

impl<R: RegisterIo> Doorbell for Mailbox<R> {
    fn ring(&mut self) {
        match self {
            Self::Apcs { regs, offset, bit } => regs.write32(*offset, 1 << *bit),
            Self::Ipcc {
                regs,
                client,
                signal,
            } => regs.write32(
                IPCC_SEND,
                (*client << IPCC_CLIENT_SHIFT) | (*signal & 0xffff),
            ),
        }
    }
}

/// What the coprocessor did, as [`Glink::poll`] reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The versions were agreed: channels can be opened.
    Ready,
    /// Channel `channel` is open both ways.
    Opened(usize),
    /// A whole message arrived on channel `channel`.
    Message(usize, Vec<u8>),
    /// The coprocessor closed channel `channel`.
    Closed(usize),
}

/// Why a send failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlinkError {
    /// SMEM refused an item.
    Smem(SmemError),
    /// The coprocessor never made its ring.
    NoRing,
    /// Our ring has no room now: poll and try again.
    Full,
    /// The channel is not open.
    NotOpen,
    /// The coprocessor advertised no free intent big enough: one was asked for, so poll and
    /// try again.
    NoIntent,
}

impl From<SmemError> for GlinkError {
    fn from(error: SmemError) -> Self {
        Self::Smem(error)
    }
}

#[derive(Debug, Clone, Copy)]
struct RemoteIntent {
    id: u32,
    bytes: u32,
    in_use: bool,
}

#[derive(Debug)]
struct Channel {
    name: Vec<u8>,
    local_id: u16,
    remote_id: Option<u16>,
    acknowledged: bool,
    remote_intents: Vec<RemoteIntent>,
    next_intent: u32,
    partial: Vec<u8>,
}

impl Channel {
    fn is_open(&self) -> bool {
        self.acknowledged && self.remote_id.is_some()
    }
}

/// One GLINK edge: the rings in SMEM partition `partition`, the doorbell and the channels.
pub struct Glink<R: RegisterIo, D: Doorbell> {
    smem: Smem<R>,
    partition: Partition,
    descriptor: usize,
    tx: Item,
    rx: Option<Item>,
    doorbell: D,
    features: u32,
    channels: Vec<Channel>,
}

fn read_ring(memory: &impl RegisterIo, ring: &Item, at: usize, out: &mut [u8]) {
    let mut place = at;
    for byte in out.iter_mut() {
        *byte = memory.read8(ring.at + place);
        place = (place + 1) % ring.bytes;
    }
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

impl<R: RegisterIo, D: Doorbell> Glink<R, D> {
    /// The edge to the coprocessor that shares `partition` of `smem`, ringing `doorbell`:
    /// allocates the descriptor and our ring when the coprocessor has not, and starts both rings
    /// from their beginning, whatever an earlier user left in them. The caller holds SMEM's
    /// hardware mutex.
    pub fn new(smem: Smem<R>, partition: Partition, doorbell: D) -> Result<Self, GlinkError> {
        let descriptor = smem.allocate(&partition, DESCRIPTOR_ITEM, DESCRIPTOR_BYTES)?;
        if descriptor.bytes != DESCRIPTOR_BYTES {
            return Err(GlinkError::Smem(SmemError::Damaged));
        }
        let tx = smem.allocate(&partition, TX_RING_ITEM, TX_RING_BYTES)?;
        let edge = Self {
            smem,
            partition,
            descriptor: descriptor.at,
            tx,
            rx: None,
            doorbell,
            features: INTENT_REUSE,
            channels: Vec::new(),
        };
        edge.set_descriptor_word(TX_HEAD, 0);
        edge.set_descriptor_word(RX_TAIL, 0);
        Ok(edge)
    }

    fn memory(&self) -> &R {
        &self.smem.memory
    }

    fn descriptor_word(&self, field: usize) -> usize {
        self.memory().read32(self.descriptor + field) as usize
    }

    fn set_descriptor_word(&self, field: usize, value: usize) {
        self.memory().write32(self.descriptor + field, value as u32);
    }

    fn rx_ring(&mut self) -> Option<Item> {
        if self.rx.is_none() {
            self.rx = self
                .smem
                .get(&self.partition, RX_RING_ITEM)
                .ok()
                .flatten()
                .filter(|ring| ring.bytes != 0);
        }
        self.rx
    }

    fn rx_available(&mut self) -> usize {
        let Some(ring) = self.rx_ring() else {
            return 0;
        };
        let head = self.descriptor_word(RX_HEAD);
        let tail = self.descriptor_word(RX_TAIL);
        match head < tail {
            true => ring.bytes - tail + head,
            false => head - tail,
        }
    }

    fn rx_peek(&mut self, offset: usize, out: &mut [u8]) {
        let Some(ring) = self.rx_ring() else {
            return;
        };
        let at = (self.descriptor_word(RX_TAIL) + offset) % ring.bytes;
        read_ring(self.memory(), &ring, at, out);
    }

    fn rx_advance(&mut self, count: usize) {
        let Some(ring) = self.rx_ring() else {
            return;
        };
        let tail = (self.descriptor_word(RX_TAIL) + count) % ring.bytes;
        self.set_descriptor_word(RX_TAIL, tail);
    }

    fn tx_available(&self) -> usize {
        let head = self.descriptor_word(TX_HEAD);
        let tail = self.descriptor_word(TX_TAIL);
        let free = match tail <= head {
            true => self.tx.bytes - head + tail,
            false => tail - head,
        };
        free.saturating_sub(FULL_RESERVE + BLOCKED_RESERVE)
    }

    fn write(&mut self, message: &[u8]) -> Result<(), GlinkError> {
        let padded = message.len().next_multiple_of(ALIGNMENT);
        if self.tx_available() < padded {
            return Err(GlinkError::Full);
        }
        let mut head = self.descriptor_word(TX_HEAD);
        for &byte in message {
            self.memory().write8(self.tx.at + head, byte);
            head = (head + 1) % self.tx.bytes;
        }
        head = head.next_multiple_of(ALIGNMENT) % self.tx.bytes;
        self.set_descriptor_word(TX_HEAD, head);
        self.doorbell.ring();
        Ok(())
    }

    fn command(
        &mut self,
        command: u16,
        first: u16,
        second: u32,
        extra: &[u8],
    ) -> Result<(), GlinkError> {
        let mut message = Vec::with_capacity(COMMAND_BYTES + extra.len());
        message.extend_from_slice(&command.to_le_bytes());
        message.extend_from_slice(&first.to_le_bytes());
        message.extend_from_slice(&second.to_le_bytes());
        message.extend_from_slice(extra);
        self.write(&message)
    }

    /// Gives SMEM and the doorbell back, as restarting the coprocessor needs (#235).
    pub fn into_parts(self) -> (Smem<R>, D) {
        (self.smem, self.doorbell)
    }

    /// Starts the version negotiation.
    pub fn start(&mut self) -> Result<(), GlinkError> {
        self.command(VERSION, PROTOCOL_VERSION, self.features, &[])
    }

    /// Answers the coprocessor's opening of the channel named `name` (without its NUL), such
    /// as `PMIC_RTR_ADSP_APPS`: the channel's number.
    pub fn listen(&mut self, name: &[u8]) -> usize {
        let local_id = FIRST_LOCAL_ID + self.channels.len() as u16;
        self.channels.push(Channel {
            name: name.to_vec(),
            local_id,
            remote_id: None,
            acknowledged: false,
            remote_intents: Vec::new(),
            next_intent: 1,
            partial: Vec::new(),
        });
        self.channels.len() - 1
    }

    fn by_remote(&self, remote: u16) -> Option<usize> {
        self.channels
            .iter()
            .position(|channel| channel.remote_id == Some(remote))
    }

    fn advertise(&mut self, channel: usize, count: u32, bytes: u32) -> Result<(), GlinkError> {
        let local_id = self.channels[channel].local_id;
        let mut entries = Vec::with_capacity(count as usize * 8);
        for _ in 0..count {
            let id = self.channels[channel].next_intent;
            self.channels[channel].next_intent += 1;
            entries.extend_from_slice(&bytes.to_le_bytes());
            entries.extend_from_slice(&id.to_le_bytes());
        }
        self.command(INTENT, local_id, count, &entries)
    }

    fn opened(&mut self, channel: usize, events: &mut Vec<Event>) {
        if self.channels[channel].is_open() {
            let _ = self.advertise(channel, LOCAL_INTENTS, LOCAL_INTENT_BYTES);
            events.push(Event::Opened(channel));
        }
    }

    fn on_open(
        &mut self,
        remote: u16,
        name_bytes: usize,
        events: &mut Vec<Event>,
    ) -> Option<usize> {
        let consumed = (COMMAND_BYTES + name_bytes).next_multiple_of(ALIGNMENT);
        if self.rx_available() < consumed {
            return None;
        }
        let mut name = vec![0u8; name_bytes];
        self.rx_peek(COMMAND_BYTES, &mut name);
        let name = name.split(|&byte| byte == 0).next().unwrap_or(&[]).to_vec();
        if let Some(channel) = self
            .channels
            .iter()
            .position(|channel| channel.name == name)
        {
            self.channels[channel].remote_id = Some(remote);
            let local_id = self.channels[channel].local_id;
            let mut announced = name.clone();
            announced.push(0);
            let _ = self.command(OPEN_ACK, remote, 0, &[]);
            let _ = self.command(OPEN, local_id, announced.len() as u32, &announced);
            self.opened(channel, events);
        }
        Some(consumed)
    }

    fn on_intents(&mut self, remote: u16, count: u32) -> Option<usize> {
        let consumed = (COMMAND_BYTES + count as usize * 8).next_multiple_of(ALIGNMENT);
        if self.rx_available() < consumed {
            return None;
        }
        let mut entries = vec![0u8; count as usize * 8];
        self.rx_peek(COMMAND_BYTES, &mut entries);
        if let Some(channel) = self.by_remote(remote) {
            for entry in entries.chunks_exact(8) {
                self.channels[channel].remote_intents.push(RemoteIntent {
                    bytes: word(entry, 0),
                    id: word(entry, 4),
                    in_use: false,
                });
            }
        }
        Some(consumed)
    }

    fn on_data(&mut self, available: usize, events: &mut Vec<Event>) -> Option<usize> {
        if available < DATA_HEADER_BYTES {
            return None;
        }
        let mut header = [0u8; DATA_HEADER_BYTES];
        self.rx_peek(0, &mut header);
        let remote = u16::from_le_bytes([header[2], header[3]]);
        let intent = word(&header, 4);
        let chunk = word(&header, 8) as usize;
        let left = word(&header, 12);
        let consumed = (DATA_HEADER_BYTES + chunk).next_multiple_of(ALIGNMENT);
        if available < DATA_HEADER_BYTES + chunk {
            return None;
        }
        let Some(channel) = self.by_remote(remote) else {
            return Some(consumed);
        };
        let mut data = vec![0u8; chunk];
        self.rx_peek(DATA_HEADER_BYTES, &mut data);
        if self.channels[channel].partial.len() + chunk <= LARGEST_MESSAGE {
            self.channels[channel].partial.extend_from_slice(&data);
        }
        if left == 0 {
            let message = core::mem::take(&mut self.channels[channel].partial);
            events.push(Event::Message(channel, message));
            let local_id = self.channels[channel].local_id;
            if self.features & INTENT_REUSE != 0 {
                let _ = self.command(RX_DONE_REUSE, local_id, intent, &[]);
            } else {
                let _ = self.command(RX_DONE, local_id, intent, &[]);
                let _ = self.advertise(channel, 1, LOCAL_INTENT_BYTES);
            }
        }
        Some(consumed)
    }

    fn on_command(
        &mut self,
        (command, first, second): (u16, u16, u32),
        available: usize,
        events: &mut Vec<Event>,
    ) -> Option<usize> {
        match command {
            VERSION => {
                if first != 0 {
                    self.features &= second;
                    let _ = self.command(VERSION_ACK, PROTOCOL_VERSION, self.features, &[]);
                }
            }
            VERSION_ACK => {
                if first != 0 {
                    if second == self.features {
                        events.push(Event::Ready);
                    } else {
                        self.features &= second;
                        let _ = self.start();
                    }
                }
            }
            OPEN => return self.on_open(first, (second & 0xffff) as usize, events),
            OPEN_ACK => {
                if let Some(channel) = self
                    .channels
                    .iter()
                    .position(|channel| channel.local_id == first)
                {
                    self.channels[channel].acknowledged = true;
                    self.opened(channel, events);
                }
            }
            CLOSE => {
                let _ = self.command(CLOSE_ACK, first, 0, &[]);
                if let Some(channel) = self.by_remote(first) {
                    let closed = &mut self.channels[channel];
                    closed.remote_id = None;
                    closed.acknowledged = false;
                    closed.remote_intents.clear();
                    closed.partial.clear();
                    events.push(Event::Closed(channel));
                }
            }
            INTENT => return self.on_intents(first, second),
            RX_DONE | RX_DONE_REUSE => {
                if let Some(channel) = self.by_remote(first) {
                    let intents = &mut self.channels[channel].remote_intents;
                    if command == RX_DONE {
                        intents.retain(|intent| intent.id != second);
                    } else if let Some(intent) =
                        intents.iter_mut().find(|intent| intent.id == second)
                    {
                        intent.in_use = false;
                    }
                }
            }
            RX_INTENT_REQUEST => {
                if let Some(channel) = self.by_remote(first) {
                    let local_id = self.channels[channel].local_id;
                    let _ = self.advertise(channel, 1, second.max(LOCAL_INTENT_BYTES));
                    let _ = self.command(RX_INTENT_REQUEST_ACK, local_id, 1, &[]);
                }
            }
            TX_DATA | TX_DATA_CONTINUED => return self.on_data(available, events),
            READ_NOTIFY => self.doorbell.ring(),
            CLOSE_ACK | RX_INTENT_REQUEST_ACK | SIGNALS => {}
            _ => return None,
        }
        Some(COMMAND_BYTES)
    }

    /// Reads everything the coprocessor wrote, answers what GLINK itself answers and returns
    /// what happened.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let available = self.rx_available();
            if available < COMMAND_BYTES {
                break;
            }
            let mut header = [0u8; COMMAND_BYTES];
            self.rx_peek(0, &mut header);
            let command = u16::from_le_bytes([header[0], header[1]]);
            let first = u16::from_le_bytes([header[2], header[3]]);
            let second = word(&header, 4);
            match self.on_command((command, first, second), available, &mut events) {
                Some(consumed) => self.rx_advance(consumed),
                None => break,
            }
        }
        events
    }

    /// Whether channel `channel` is open both ways.
    pub fn is_open(&self, channel: usize) -> bool {
        self.channels.get(channel).is_some_and(Channel::is_open)
    }

    /// Sends `message` on channel `channel` into the smallest free intent the coprocessor
    /// advertised that holds it.
    pub fn send(&mut self, channel: usize, message: &[u8]) -> Result<(), GlinkError> {
        let open = self.channels.get(channel).ok_or(GlinkError::NotOpen)?;
        if !open.is_open() {
            return Err(GlinkError::NotOpen);
        }
        let local_id = open.local_id;
        let length = message.len() as u32;
        let chosen = open
            .remote_intents
            .iter()
            .enumerate()
            .filter(|(_, intent)| !intent.in_use && intent.bytes >= length)
            .min_by_key(|(_, intent)| intent.bytes)
            .map(|(index, intent)| (index, intent.id));
        let Some((index, intent)) = chosen else {
            self.command(RX_INTENT_REQUEST, local_id, length, &[])?;
            return Err(GlinkError::NoIntent);
        };
        let mut packet = Vec::with_capacity(DATA_HEADER_BYTES + message.len());
        packet.extend_from_slice(&TX_DATA.to_le_bytes());
        packet.extend_from_slice(&local_id.to_le_bytes());
        packet.extend_from_slice(&intent.to_le_bytes());
        packet.extend_from_slice(&length.to_le_bytes());
        packet.extend_from_slice(&0u32.to_le_bytes());
        packet.extend_from_slice(message);
        self.write(&packet)?;
        self.channels[channel].remote_intents[index].in_use = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qualcomm::smem::tests::{Memory, REGION_BYTES, region};

    #[derive(Default)]
    struct Rings(u32);

    impl Doorbell for &mut Rings {
        fn ring(&mut self) {
            self.0 += 1;
        }
    }

    fn command(command: u16, first: u16, second: u32, extra: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&command.to_le_bytes());
        bytes.extend_from_slice(&first.to_le_bytes());
        bytes.extend_from_slice(&second.to_le_bytes());
        bytes.extend_from_slice(extra);
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        bytes
    }

    fn remote_writes(memory: &Memory, smem: &Smem<&Memory>, partition: &Partition, bytes: &[u8]) {
        let ring = smem.get(partition, RX_RING_ITEM).unwrap().unwrap();
        let descriptor = smem.get(partition, DESCRIPTOR_ITEM).unwrap().unwrap();
        let io = &memory;
        let mut head = io.read32(descriptor.at + RX_HEAD) as usize;
        for &byte in bytes {
            io.write8(ring.at + head, byte);
            head = (head + 1) % ring.bytes;
        }
        io.write32(descriptor.at + RX_HEAD, head as u32);
    }

    fn tx_bytes(memory: &Memory, glink: &Glink<&Memory, &mut Rings>) -> Vec<u8> {
        let head = glink.descriptor_word(TX_HEAD);
        memory.0.borrow()[glink.tx.at..glink.tx.at + head].to_vec()
    }

    #[test]
    fn a_new_edge_starts_its_rings_from_their_beginning_again() {
        let memory = region(2);
        let smem = Smem {
            memory: &memory,
            bytes: REGION_BYTES,
        };
        let partition = smem.partition(2).unwrap();
        let used = smem
            .allocate(&partition, DESCRIPTOR_ITEM, DESCRIPTOR_BYTES)
            .unwrap();
        let io = &memory;
        io.write32(used.at + TX_HEAD, 72);
        io.write32(used.at + RX_TAIL, 40);
        let mut rings = Rings::default();
        let glink = Glink::new(smem, partition, &mut rings).unwrap();
        assert_eq!(glink.descriptor_word(TX_HEAD), 0);
        assert_eq!(glink.descriptor_word(RX_TAIL), 0);
    }

    #[test]
    fn the_coprocessors_channel_opens_and_carries_messages_both_ways() {
        let memory = region(2);
        let smem = Smem {
            memory: &memory,
            bytes: REGION_BYTES,
        };
        let partition = smem.partition(2).unwrap();
        smem.allocate(&partition, RX_RING_ITEM, 1024).unwrap();
        let mut rings = Rings::default();
        let mut glink = Glink::new(smem, partition, &mut rings).unwrap();
        let channel = glink.listen(b"PMIC_RTR_ADSP_APPS");
        glink.start().unwrap();
        let checker = Smem {
            memory: &memory,
            bytes: REGION_BYTES,
        };
        let mut incoming = command(VERSION_ACK, 1, INTENT_REUSE, &[]);
        incoming.extend(command(OPEN, 7, 19, b"PMIC_RTR_ADSP_APPS\0"));
        incoming.extend(command(OPEN_ACK, 1, 0, &[]));
        let mut intents = Vec::new();
        intents.extend_from_slice(&64u32.to_le_bytes());
        intents.extend_from_slice(&9u32.to_le_bytes());
        incoming.extend(command(INTENT, 7, 1, &intents));
        let mut data = command(TX_DATA, 7, 3, &[]);
        data.truncate(8);
        data.extend_from_slice(&4u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&[1, 2, 3, 4]);
        data.resize(24, 0);
        incoming.extend(data);
        remote_writes(&memory, &checker, &partition, &incoming);
        let events = glink.poll();
        assert_eq!(
            events,
            [
                Event::Ready,
                Event::Opened(channel),
                Event::Message(channel, vec![1, 2, 3, 4])
            ]
        );
        assert!(glink.is_open(channel));
        glink.send(channel, &[9; 12]).unwrap();
        assert_eq!(glink.send(channel, &[9; 12]), Err(GlinkError::NoIntent));
        let sent = tx_bytes(&memory, &glink);
        assert_eq!(sent[..8], command(VERSION, 1, INTENT_REUSE, &[])[..]);
        assert!(
            sent.windows(8)
                .any(|window| window == command(OPEN_ACK, 7, 0, &[]).as_slice())
        );
        assert!(
            sent.windows(8)
                .any(|window| window == command(RX_DONE_REUSE, 1, 3, &[]).as_slice())
        );
        assert!(sent.windows(4).any(|window| window == [9, 0, 1, 0]));
        assert!(rings.0 >= 5);
    }
}
