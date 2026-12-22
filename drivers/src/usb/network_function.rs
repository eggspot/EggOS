//! What a computer sees when EggOS is plugged into it as a USB device (#239): a network
//! adapter of the USB CDC NCM class, which Windows, macOS and Linux bring a driver for. The
//! descriptors, the class's requests, and the transfer blocks frames travel in; no hardware
//! here, [`super::dwc3_device`] carries it.

use super::Setup;
use alloc::vec::Vec;

/// The notification endpoint's number, IN.
pub const NOTIFY_ENDPOINT: u8 = 1;
/// The number both bulk endpoints share, one IN and one OUT.
pub const DATA_ENDPOINT: u8 = 2;
/// The largest packet of the notification endpoint.
pub const NOTIFY_PACKET: u16 = 16;
/// The notification endpoint's interval as its descriptor gives it, 32 ms on fast buses.
pub const NOTIFY_INTERVAL: u8 = 9;
/// The bytes of the largest transfer block, either way.
pub const BLOCK_BYTES: usize = 16 * 1024;
/// The longest Ethernet frame, without its checksum.
pub const FRAME_BYTES: usize = 1514;

const VENDOR: u16 = 0x1209;
const PRODUCT: u16 = 0x0001;
const RELEASE: u16 = 0x0100;

const DEVICE: u8 = 1;
const CONFIGURATION: u8 = 2;
const STRING: u8 = 3;
const INTERFACE: u8 = 4;
const ENDPOINT: u8 = 5;
const DEVICE_QUALIFIER: u8 = 6;
const INTERFACE_ASSOCIATION: u8 = 11;
const BINARY_OBJECT_STORE: u8 = 15;
const DEVICE_CAPABILITY: u8 = 16;
const CLASS_INTERFACE: u8 = 0x24;
const ENDPOINT_COMPANION: u8 = 0x30;

const TEXT_MAKER: u8 = 1;
const TEXT_PRODUCT: u8 = 2;
const TEXT_HOST_ADDRESS: u8 = 3;
const ENGLISH_US: [u8; 4] = [4, STRING, 0x09, 0x04];

const CONTROL_INTERFACE: u8 = 0;
const DATA_INTERFACE: u8 = 1;
const INTERFACES: u8 = 2;
const COMMUNICATIONS: u8 = 0x02;
const NETWORK_CONTROL_MODEL: u8 = 0x0d;
const CLASS_DATA: u8 = 0x0a;
const TRANSFER_BLOCK_PROTOCOL: u8 = 0x01;
const BULK: u8 = 2;
const INTERRUPT: u8 = 3;
const SELF_POWERED: u8 = 0xc0;

const GET_STATUS: u8 = 0;
const CLEAR_FEATURE: u8 = 1;
const SET_FEATURE: u8 = 3;
const SET_ADDRESS: u8 = 5;
const GET_DESCRIPTOR: u8 = 6;
const GET_CONFIGURATION: u8 = 8;
const SET_CONFIGURATION: u8 = 9;
const GET_INTERFACE: u8 = 10;
const SET_INTERFACE: u8 = 11;
const SET_SYSTEM_EXIT_LATENCY: u8 = 48;
const SET_ISOCHRONOUS_DELAY: u8 = 49;
const FEATURE_ENDPOINT_HALT: u16 = 0;

const SET_PACKET_FILTER: u8 = 0x43;
const GET_BLOCK_PARAMETERS: u8 = 0x80;
const GET_BLOCK_FORMAT: u8 = 0x83;
const SET_BLOCK_FORMAT: u8 = 0x84;
const GET_BLOCK_INPUT_SIZE: u8 = 0x85;
const SET_BLOCK_INPUT_SIZE: u8 = 0x86;
const LEAST_INPUT_SIZE: usize = 2048;

const TO_HOST: u8 = 0x80;
const KIND: u8 = 0x60;
const KIND_STANDARD: u8 = 0x00;
const KIND_CLASS: u8 = 0x20;
const RECIPIENT: u8 = 0x1f;
const TO_DEVICE: u8 = 0;
const TO_INTERFACE: u8 = 1;
const TO_ENDPOINT: u8 = 2;

const HEADER_SIGNATURE: u32 = 0x484d_434e;
const POINTERS_SIGNATURE: u32 = 0x304d_434e;
const POINTERS_WITH_CHECKSUMS: u32 = 0x314d_434e;
const HEADER_BYTES: usize = 12;
const POINTERS_BYTES: usize = 8;
const POINTER_BYTES: usize = 4;
const CHECKSUM_BYTES: usize = 4;
const MOST_FRAMES: usize = 32;
const POINTERS_AT: usize = HEADER_BYTES;
const FRAMES_AT: usize = POINTERS_AT + POINTERS_BYTES + (MOST_FRAMES + 1) * POINTER_BYTES;
const ALIGNMENT: usize = 4;

/// How fast the bus runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Speed {
    Full,
    #[default]
    High,
    Super,
}

impl Speed {
    /// The largest packet of a bulk endpoint.
    pub fn bulk_packet(self) -> u16 {
        match self {
            Self::Full => 64,
            Self::High => 512,
            Self::Super => 1024,
        }
    }

    fn megabits(self) -> u32 {
        match self {
            Self::Full => 12,
            Self::High => 480,
            Self::Super => 5000,
        }
    }
}

/// What the controller does about a control request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Sends these bytes, cut to the length asked for.
    Data(Vec<u8>),
    /// Takes the request's data stage, then calls [`NetworkFunction::take_data`].
    WantsData,
    /// Acknowledges it.
    Done,
    /// Acknowledges it and takes the bus address.
    Address(u8),
    /// Acknowledges it with the configuration chosen, or none.
    Configured(bool),
    /// Acknowledges it with the data endpoints on, or off.
    DataEndpoints(bool),
    /// Halts endpoint address `0`, or lets it go.
    Halt(u8, bool),
    /// Refuses it.
    Stall,
}

/// The adapter a computer sees, with the hardware address it takes for its end of the link.
#[derive(Debug)]
pub struct NetworkFunction {
    host_address: [u8; 6],
    configured: bool,
    carries_data: bool,
    input_size: usize,
    halted: [bool; 2 * (DATA_ENDPOINT as usize + 1)],
}

fn text(words: &str) -> Vec<u8> {
    let mut bytes = Vec::from([0, STRING]);
    bytes.extend(words.encode_utf16().flat_map(u16::to_le_bytes));
    bytes[0] = bytes.len() as u8;
    bytes
}

fn endpoint(bytes: &mut Vec<u8>, address: u8, kind: u8, packet: u16, interval: u8, speed: Speed) {
    bytes.extend_from_slice(&[7, ENDPOINT, address, kind]);
    bytes.extend_from_slice(&packet.to_le_bytes());
    bytes.push(interval);
    if speed == Speed::Super {
        let per_interval = if kind == INTERRUPT { packet } else { 0 };
        bytes.extend_from_slice(&[6, ENDPOINT_COMPANION, 0, 0]);
        bytes.extend_from_slice(&per_interval.to_le_bytes());
    }
}

fn endpoint_slot(address: u8) -> Option<usize> {
    let number = usize::from(address & 0xf);
    (number <= usize::from(DATA_ENDPOINT))
        .then_some(number * 2 + usize::from(address & TO_HOST != 0))
}

impl NetworkFunction {
    /// The adapter whose computer end takes `host_address`.
    pub fn new(host_address: [u8; 6]) -> Self {
        Self {
            host_address,
            configured: false,
            carries_data: false,
            input_size: BLOCK_BYTES,
            halted: Default::default(),
        }
    }

    /// Whether the computer's driver switched the data endpoints on.
    pub fn carries_data(&self) -> bool {
        self.carries_data
    }

    /// The largest transfer block the computer's driver takes.
    pub fn input_size(&self) -> usize {
        self.input_size
    }

    /// Forgets what the computer set, as a bus reset or an unplugged cable asks.
    pub fn reset(&mut self) {
        *self = Self::new(self.host_address);
    }

    fn device(&self, speed: Speed) -> Vec<u8> {
        let (version, packet): (u16, u8) = match speed {
            Speed::Super => (0x0300, 9),
            _ => (0x0210, 64),
        };
        let mut bytes = Vec::from([18, DEVICE]);
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&[0xef, 2, 1, packet]);
        for number in [VENDOR, PRODUCT, RELEASE] {
            bytes.extend_from_slice(&number.to_le_bytes());
        }
        bytes.extend_from_slice(&[TEXT_MAKER, TEXT_PRODUCT, 0, 1]);
        bytes
    }

    fn configuration(&self, speed: Speed) -> Vec<u8> {
        let frame = FRAME_BYTES as u16;
        let mut bytes = Vec::from([9, CONFIGURATION, 0, 0, INTERFACES, 1, 0, SELF_POWERED, 0]);
        bytes.extend_from_slice(&[
            8,
            INTERFACE_ASSOCIATION,
            CONTROL_INTERFACE,
            INTERFACES,
            COMMUNICATIONS,
            NETWORK_CONTROL_MODEL,
            0,
            0,
        ]);
        bytes.extend_from_slice(&[
            9,
            INTERFACE,
            CONTROL_INTERFACE,
            0,
            1,
            COMMUNICATIONS,
            NETWORK_CONTROL_MODEL,
            0,
            0,
        ]);
        bytes.extend_from_slice(&[5, CLASS_INTERFACE, 0x00, 0x10, 0x01]);
        bytes.extend_from_slice(&[5, CLASS_INTERFACE, 0x06, CONTROL_INTERFACE, DATA_INTERFACE]);
        bytes.extend_from_slice(&[13, CLASS_INTERFACE, 0x0f, TEXT_HOST_ADDRESS, 0, 0, 0, 0]);
        bytes.extend_from_slice(&frame.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0]);
        bytes.extend_from_slice(&[6, CLASS_INTERFACE, 0x1a, 0x00, 0x01, 0x00]);
        let interval = match speed {
            Speed::Full => 32,
            _ => NOTIFY_INTERVAL,
        };
        endpoint(
            &mut bytes,
            TO_HOST | NOTIFY_ENDPOINT,
            INTERRUPT,
            NOTIFY_PACKET,
            interval,
            speed,
        );
        for (alternate, endpoints) in [(0, 0), (1, 2)] {
            bytes.extend_from_slice(&[
                9,
                INTERFACE,
                DATA_INTERFACE,
                alternate,
                endpoints,
                CLASS_DATA,
                0,
                TRANSFER_BLOCK_PROTOCOL,
                0,
            ]);
        }
        for address in [TO_HOST | DATA_ENDPOINT, DATA_ENDPOINT] {
            endpoint(&mut bytes, address, BULK, speed.bulk_packet(), 0, speed);
        }
        let total = (bytes.len() as u16).to_le_bytes();
        bytes[2..4].copy_from_slice(&total);
        bytes
    }

    fn capabilities() -> Vec<u8> {
        let mut bytes = Vec::from([5, BINARY_OBJECT_STORE, 0, 0, 2]);
        bytes.extend_from_slice(&[7, DEVICE_CAPABILITY, 2, 0, 0, 0, 0]);
        bytes.extend_from_slice(&[10, DEVICE_CAPABILITY, 3, 0, 0x0e, 0, 1, 10, 0xff, 0x07]);
        let total = (bytes.len() as u16).to_le_bytes();
        bytes[2..4].copy_from_slice(&total);
        bytes
    }

    fn string(&self, index: u8) -> Option<Vec<u8>> {
        match index {
            0 => Some(ENGLISH_US.to_vec()),
            TEXT_MAKER => Some(text("EggOS")),
            TEXT_PRODUCT => Some(text("EggOS USB network")),
            TEXT_HOST_ADDRESS => {
                let digit = |nibble: u8| b"0123456789ABCDEF"[usize::from(nibble)];
                let digits: Vec<u8> = self
                    .host_address
                    .iter()
                    .flat_map(|byte| [digit(byte >> 4), digit(byte & 0xf)])
                    .collect();
                core::str::from_utf8(&digits).ok().map(text)
            }
            _ => None,
        }
    }

    fn descriptor(&self, value: u16, speed: Speed) -> Option<Vec<u8>> {
        match (value >> 8) as u8 {
            DEVICE => Some(self.device(speed)),
            CONFIGURATION => Some(self.configuration(speed)),
            STRING => self.string(value as u8),
            BINARY_OBJECT_STORE => Some(Self::capabilities()),
            DEVICE_QUALIFIER if speed != Speed::Super => Some(Vec::from([
                10,
                DEVICE_QUALIFIER,
                0x10,
                0x02,
                0xef,
                2,
                1,
                64,
                1,
                0,
            ])),
            _ => None,
        }
    }

    fn standard(&mut self, setup: &Setup, speed: Speed) -> Answer {
        let recipient = setup.request_type & RECIPIENT;
        let slot = endpoint_slot(setup.index as u8);
        match (setup.request, recipient) {
            (GET_DESCRIPTOR, TO_DEVICE) => self
                .descriptor(setup.value, speed)
                .map_or(Answer::Stall, Answer::Data),
            (SET_ADDRESS, TO_DEVICE) if setup.value < 128 => Answer::Address(setup.value as u8),
            (GET_CONFIGURATION, TO_DEVICE) => Answer::Data(Vec::from([u8::from(self.configured)])),
            (SET_CONFIGURATION, TO_DEVICE) if setup.value <= 1 => {
                self.configured = setup.value == 1;
                self.carries_data = false;
                self.halted = Default::default();
                Answer::Configured(self.configured)
            }
            (GET_INTERFACE, TO_INTERFACE) if self.configured => match setup.index as u8 {
                CONTROL_INTERFACE => Answer::Data(Vec::from([0])),
                DATA_INTERFACE => Answer::Data(Vec::from([u8::from(self.carries_data)])),
                _ => Answer::Stall,
            },
            (SET_INTERFACE, TO_INTERFACE) if self.configured => {
                match (setup.index as u8, setup.value) {
                    (CONTROL_INTERFACE, 0) => Answer::Done,
                    (DATA_INTERFACE, 0 | 1) => {
                        self.carries_data = setup.value == 1;
                        self.input_size = BLOCK_BYTES;
                        Answer::DataEndpoints(self.carries_data)
                    }
                    _ => Answer::Stall,
                }
            }
            (GET_STATUS, TO_DEVICE) => Answer::Data(Vec::from([1, 0])),
            (GET_STATUS, TO_INTERFACE) => Answer::Data(Vec::from([0, 0])),
            (GET_STATUS, TO_ENDPOINT) => slot.map_or(Answer::Stall, |slot| {
                Answer::Data(Vec::from([u8::from(self.halted[slot]), 0]))
            }),
            (CLEAR_FEATURE | SET_FEATURE, TO_ENDPOINT) if setup.value == FEATURE_ENDPOINT_HALT => {
                match slot {
                    Some(0 | 1) => Answer::Done,
                    Some(slot) if self.configured => {
                        let halts = setup.request == SET_FEATURE;
                        self.halted[slot] = halts;
                        Answer::Halt(setup.index as u8, halts)
                    }
                    _ => Answer::Stall,
                }
            }
            (CLEAR_FEATURE | SET_FEATURE, TO_DEVICE | TO_INTERFACE) if speed == Speed::Super => {
                Answer::Done
            }
            (SET_SYSTEM_EXIT_LATENCY, TO_DEVICE) => Answer::WantsData,
            (SET_ISOCHRONOUS_DELAY, TO_DEVICE) => Answer::Done,
            _ => Answer::Stall,
        }
    }

    fn block_parameters() -> Vec<u8> {
        let mut bytes = Vec::from([28, 0, 1, 0]);
        for _ in 0..2 {
            bytes.extend_from_slice(&(BLOCK_BYTES as u32).to_le_bytes());
            for number in [ALIGNMENT as u16, 0, ALIGNMENT as u16, 0] {
                bytes.extend_from_slice(&number.to_le_bytes());
            }
        }
        bytes
    }

    fn class(&mut self, setup: &Setup) -> Answer {
        if !self.configured || setup.index as u8 != CONTROL_INTERFACE {
            return Answer::Stall;
        }
        match setup.request {
            GET_BLOCK_PARAMETERS => Answer::Data(Self::block_parameters()),
            GET_BLOCK_FORMAT => Answer::Data(Vec::from([0, 0])),
            SET_BLOCK_FORMAT if setup.value == 0 => Answer::Done,
            GET_BLOCK_INPUT_SIZE => Answer::Data((self.input_size as u32).to_le_bytes().to_vec()),
            SET_BLOCK_INPUT_SIZE if setup.length >= 4 => Answer::WantsData,
            SET_PACKET_FILTER => Answer::Done,
            _ => Answer::Stall,
        }
    }

    /// Answers a control request on a bus running at `speed`.
    pub fn request(&mut self, setup: &Setup, speed: Speed) -> Answer {
        let answer = match setup.request_type & KIND {
            KIND_STANDARD => self.standard(setup, speed),
            KIND_CLASS => self.class(setup),
            _ => Answer::Stall,
        };
        match &answer {
            Answer::Data(_) if !setup.is_in() => Answer::Stall,
            Answer::WantsData if setup.is_in() || setup.length == 0 => Answer::Stall,
            _ => answer,
        }
    }

    /// Takes the data stage of a request answered with [`Answer::WantsData`]: whether its
    /// contents are right.
    pub fn take_data(&mut self, setup: &Setup, data: &[u8]) -> bool {
        if setup.request_type & KIND != KIND_CLASS {
            return true;
        }
        let Some(size) = data.first_chunk::<4>() else {
            return false;
        };
        let size = u32::from_le_bytes(*size) as usize;
        let fits = (LEAST_INPUT_SIZE..=BLOCK_BYTES).contains(&size);
        if fits {
            self.input_size = size;
        }
        fits
    }

    /// The notifications that tell the computer the link's speed and that it is up or down.
    pub fn notifications(&self, is_up: bool, speed: Speed) -> [Vec<u8>; 2] {
        let rate = (speed.megabits() * 1_000_000 / 2).max(1).to_le_bytes();
        let interface = [CONTROL_INTERFACE, 0];
        let mut speeds = Vec::from([0xa1, 0x2a, 0, 0]);
        speeds.extend_from_slice(&interface);
        speeds.extend_from_slice(&[8, 0]);
        speeds.extend_from_slice(&rate);
        speeds.extend_from_slice(&rate);
        let mut connection = Vec::from([0xa1, 0x00, u8::from(is_up), 0]);
        connection.extend_from_slice(&interface);
        connection.extend_from_slice(&[0, 0]);
        [speeds, connection]
    }
}

fn half(bytes: &[u8], at: usize) -> Option<usize> {
    let bytes = bytes.get(at..at.checked_add(2)?)?;
    Some(usize::from(u16::from_le_bytes([bytes[0], bytes[1]])))
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// The frames of a transfer block that arrived, one after the other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockReader {
    length: usize,
    pointers: usize,
    end: usize,
    entry: usize,
    checksum: usize,
    tables_left: usize,
}

const MOST_TABLES: usize = 32;

impl BlockReader {
    /// Reads the block in `block`; `None` when it is not one.
    pub fn new(block: &[u8]) -> Option<Self> {
        if word(block, 0)? != HEADER_SIGNATURE || half(block, 4)? != HEADER_BYTES {
            return None;
        }
        let length = match half(block, 8)? {
            0 => block.len(),
            length => length.min(block.len()),
        };
        let mut reader = Self {
            length,
            tables_left: MOST_TABLES,
            ..Self::default()
        };
        reader.open_table(block, half(block, 10)?).then_some(reader)
    }

    fn open_table(&mut self, block: &[u8], at: usize) -> bool {
        let block = &block[..self.length];
        let (Some(signature), Some(length)) = (word(block, at), half(block, at + 4)) else {
            return false;
        };
        self.checksum = match signature {
            POINTERS_SIGNATURE => 0,
            POINTERS_WITH_CHECKSUMS => CHECKSUM_BYTES,
            _ => return false,
        };
        if at < HEADER_BYTES || self.tables_left == 0 {
            return false;
        }
        self.tables_left -= 1;
        self.pointers = at;
        self.entry = at + POINTERS_BYTES;
        self.end = (at + length).min(self.length);
        true
    }

    /// Where in `block`, the one it was made for, the next frame is.
    pub fn next_frame(&mut self, block: &[u8]) -> Option<core::ops::Range<usize>> {
        let block = block.get(..self.length)?;
        loop {
            let frame = (self.entry + POINTER_BYTES <= self.end)
                .then(|| Some((half(block, self.entry)?, half(block, self.entry + 2)?)))
                .flatten()
                .filter(|&(at, length)| at != 0 && length != 0);
            let Some((at, length)) = frame else {
                let next = half(block, self.pointers + 6).filter(|&next| next != 0)?;
                if !self.open_table(block, next) {
                    return None;
                }
                continue;
            };
            self.entry += POINTER_BYTES;
            let end = at + length;
            if end <= self.length && length > self.checksum {
                return Some(at..end - self.checksum);
            }
        }
    }
}

/// A transfer block being filled with frames to send, whose bytes the caller keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockWriter {
    end: usize,
    frames: usize,
    limit: usize,
}

impl BlockWriter {
    /// An empty block of at most `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self {
            end: FRAMES_AT,
            frames: 0,
            limit: limit.min(BLOCK_BYTES),
        }
    }

    /// Whether no frame is in it.
    pub fn is_empty(&self) -> bool {
        self.frames == 0
    }

    /// Adds `frame` through `write`, which puts bytes at an offset of the block: whether there
    /// was room.
    pub fn add(&mut self, frame: &[u8], write: &mut dyn FnMut(usize, &[u8])) -> bool {
        let at = self.end.next_multiple_of(ALIGNMENT);
        let end = at + frame.len();
        if self.frames == MOST_FRAMES || end + 1 > self.limit || frame.is_empty() {
            return false;
        }
        write(at, frame);
        let mut pointer = [0u8; 4];
        pointer[..2].copy_from_slice(&(at as u16).to_le_bytes());
        pointer[2..].copy_from_slice(&(frame.len() as u16).to_le_bytes());
        let entry = POINTERS_AT + POINTERS_BYTES + self.frames * POINTER_BYTES;
        write(entry, &pointer);
        self.frames += 1;
        self.end = end;
        true
    }

    /// Completes the block with its headers, numbered `sequence`, and says how many bytes to
    /// send: never a whole number of `packet`s, so the computer sees where the block ends.
    pub fn finish(self, sequence: u16, packet: u16, write: &mut dyn FnMut(usize, &[u8])) -> usize {
        let mut length = self.end;
        if length.is_multiple_of(usize::from(packet.max(1))) {
            write(length, &[0]);
            length += 1;
        }
        let entry = POINTERS_AT + POINTERS_BYTES + self.frames * POINTER_BYTES;
        write(entry, &[0; POINTER_BYTES]);
        let table = POINTERS_BYTES + (self.frames + 1) * POINTER_BYTES;
        let mut head = [0u8; POINTERS_AT + POINTERS_BYTES];
        head[..4].copy_from_slice(&HEADER_SIGNATURE.to_le_bytes());
        head[4..6].copy_from_slice(&(HEADER_BYTES as u16).to_le_bytes());
        head[6..8].copy_from_slice(&sequence.to_le_bytes());
        head[8..10].copy_from_slice(&(length as u16).to_le_bytes());
        head[10..12].copy_from_slice(&(POINTERS_AT as u16).to_le_bytes());
        head[12..16].copy_from_slice(&POINTERS_SIGNATURE.to_le_bytes());
        head[16..18].copy_from_slice(&(table as u16).to_le_bytes());
        write(0, &head);
        length
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const HOST: [u8; 6] = [0x02, 0xab, 0x00, 0x01, 0x02, 0x03];

    fn setup(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> Setup {
        Setup {
            request_type,
            request,
            value,
            index,
            length,
        }
    }

    fn block_of(frames: &[&[u8]], packet: u16) -> Vec<u8> {
        let mut block = vec![0u8; BLOCK_BYTES];
        let mut writer = BlockWriter::new(BLOCK_BYTES);
        for frame in frames {
            assert!(writer.add(frame, &mut |at, bytes| {
                block[at..at + bytes.len()].copy_from_slice(bytes);
            }));
        }
        let length = writer.finish(7, packet, &mut |at, bytes| {
            block[at..at + bytes.len()].copy_from_slice(bytes);
        });
        block.truncate(length);
        block
    }

    #[test]
    fn frames_written_to_a_block_are_read_back() {
        let frames: [&[u8]; 3] = [&[1; 60], &[2; 1514], &[3; 61]];
        let block = block_of(&frames, 512);
        let mut reader = BlockReader::new(&block).unwrap();
        for frame in frames {
            let range = reader.next_frame(&block).unwrap();
            assert_eq!(&block[range], frame);
        }
        assert_eq!(reader.next_frame(&block), None);
    }

    #[test]
    fn a_block_never_ends_on_a_packet_boundary() {
        let filler = 1024 - FRAMES_AT;
        let block = block_of(&[&vec![9; filler]], 512);
        assert_eq!(block.len(), 1025);
    }

    #[test]
    fn a_block_that_points_outside_itself_gives_no_frame() {
        let mut block = block_of(&[&[1; 60]], 512);
        let entry = POINTERS_AT + POINTERS_BYTES;
        block[entry..entry + 2].copy_from_slice(&0xfff0u16.to_le_bytes());
        let mut reader = BlockReader::new(&block).unwrap();
        assert_eq!(reader.next_frame(&block), None);
        assert_eq!(BlockReader::new(&[0; 64]), None);
        assert_eq!(BlockReader::new(&[]), None);
    }

    #[test]
    fn tables_that_point_at_each_other_end() {
        let mut block = block_of(&[&[1; 60]], 512);
        block[POINTERS_AT + 6..POINTERS_AT + 8]
            .copy_from_slice(&(POINTERS_AT as u16).to_le_bytes());
        let mut reader = BlockReader::new(&block).unwrap();
        let mut frames = 0;
        while reader.next_frame(&block).is_some() {
            frames += 1;
        }
        assert_eq!(frames, MOST_TABLES);
    }

    #[test]
    fn the_configuration_says_its_own_length_and_has_three_endpoints() {
        let function = NetworkFunction::new(HOST);
        for speed in [Speed::Full, Speed::High, Speed::Super] {
            let bytes = function.configuration(speed);
            assert_eq!(half(&bytes, 2), Some(bytes.len()));
            let (mut at, mut endpoints) = (0, 0);
            while at < bytes.len() {
                endpoints += usize::from(bytes[at + 1] == ENDPOINT);
                at += usize::from(bytes[at]);
            }
            assert_eq!((at, endpoints), (bytes.len(), 3));
        }
    }

    #[test]
    fn the_computer_learns_its_address_as_text() {
        let function = NetworkFunction::new(HOST);
        assert_eq!(
            function.string(TEXT_HOST_ADDRESS),
            Some(text("02AB00010203"))
        );
    }

    #[test]
    fn data_flows_only_after_the_driver_chose_the_second_setting() {
        let mut function = NetworkFunction::new(HOST);
        let choose = setup(0x01, SET_INTERFACE, 1, 1, 0);
        assert_eq!(function.request(&choose, Speed::High), Answer::Stall);
        let configure = setup(0, SET_CONFIGURATION, 1, 0, 0);
        assert_eq!(
            function.request(&configure, Speed::High),
            Answer::Configured(true)
        );
        assert!(!function.carries_data());
        assert_eq!(
            function.request(&choose, Speed::High),
            Answer::DataEndpoints(true)
        );
        assert!(function.carries_data());
        function.reset();
        assert!(!function.carries_data());
    }

    #[test]
    fn the_driver_may_ask_for_smaller_blocks_but_not_absurd_ones() {
        let mut function = NetworkFunction::new(HOST);
        function.request(&setup(0, SET_CONFIGURATION, 1, 0, 0), Speed::High);
        let ask = setup(0x21, SET_BLOCK_INPUT_SIZE, 0, 0, 4);
        assert_eq!(function.request(&ask, Speed::High), Answer::WantsData);
        assert!(function.take_data(&ask, &4096u32.to_le_bytes()));
        assert_eq!(function.input_size(), 4096);
        assert!(!function.take_data(&ask, &16u32.to_le_bytes()));
        assert!(!function.take_data(&ask, &[1]));
        assert_eq!(function.input_size(), 4096);
    }

    #[test]
    fn the_block_parameters_are_28_bytes_long() {
        let bytes = NetworkFunction::block_parameters();
        assert_eq!((bytes.len(), half(&bytes, 0)), (28, Some(28)));
        assert_eq!(word(&bytes, 16), Some(BLOCK_BYTES as u32));
    }

    #[test]
    fn a_request_whose_direction_is_wrong_is_refused() {
        let mut function = NetworkFunction::new(HOST);
        let wrong = setup(0, GET_DESCRIPTOR, 0x0100, 0, 18);
        assert_eq!(function.request(&wrong, Speed::High), Answer::Stall);
    }
}
