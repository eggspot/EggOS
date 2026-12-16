//! MIPI DSI packets for any DSI host (#226, #227): a DCS write becomes a short packet with no
//! parameter or one, or a long packet whose header carries the payload's length; a generic
//! write does the same for manufacturer packets outside DCS; a DCS read is a short packet after
//! one that bounds the answer's size; the host adds the ECC and checksum. A panel with no
//! sequence of its own is woken with the standard DCS commands: out of sleep, a wait for its
//! supply and clocks to settle, then display on.

const DCS_SHORT_WRITE: u8 = 0x05;
const DCS_SHORT_WRITE_PARAMETER: u8 = 0x15;
const DCS_LONG_WRITE: u8 = 0x39;
const DCS_READ: u8 = 0x06;
const GENERIC_SHORT_WRITES: [u8; 3] = [0x03, 0x13, 0x23];
const GENERIC_LONG_WRITE: u8 = 0x29;
const SET_MAXIMUM_RETURN_SIZE: u8 = 0x37;
const COMPRESSION_MODE: u8 = 0x07;
const PICTURE_PARAMETER_SET: u8 = 0x0a;

/// The DCS command that takes a panel out of sleep.
pub const EXIT_SLEEP_MODE: u8 = 0x11;
/// The DCS command that shows the picture.
pub const SET_DISPLAY_ON: u8 = 0x29;

/// One step of a panel's power-on sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// A DCS write: the command byte, then its parameters.
    Write(&'static [u8]),
    /// A generic write, for panel controllers that take manufacturer packets outside DCS.
    GenericWrite(&'static [u8]),
    /// A wait, in milliseconds.
    Pause(u32),
}

/// The sequence that wakes a panel needing no commands of its own.
pub const WAKE: [Step; 4] = [
    Step::Write(&[EXIT_SLEEP_MODE]),
    Step::Pause(120),
    Step::Write(&[SET_DISPLAY_ON]),
    Step::Pause(20),
];

/// A packet to send on virtual channel 0: its data type, the two header bytes after it (the
/// parameters of a short packet, the payload length of a long one) and the long packet's
/// payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet<'a> {
    pub data_type: u8,
    pub header: [u8; 2],
    pub payload: &'a [u8],
}

impl Packet<'_> {
    /// Whether the packet is a long one, with a payload.
    pub fn is_long(&self) -> bool {
        matches!(
            self.data_type,
            DCS_LONG_WRITE | GENERIC_LONG_WRITE | PICTURE_PARAMETER_SET
        )
    }
}

/// The packet that writes DCS command `bytes` (the command, then its parameters), or `None`
/// when `bytes` is empty or longer than a long packet carries.
pub fn dcs_write(bytes: &[u8]) -> Option<Packet<'_>> {
    match bytes.len() {
        0 => None,
        1 => Some(Packet {
            data_type: DCS_SHORT_WRITE,
            header: [bytes[0], 0],
            payload: &[],
        }),
        2 => Some(Packet {
            data_type: DCS_SHORT_WRITE_PARAMETER,
            header: [bytes[0], bytes[1]],
            payload: &[],
        }),
        length => {
            let length = u16::try_from(length).ok()?;
            Some(Packet {
                data_type: DCS_LONG_WRITE,
                header: length.to_le_bytes(),
                payload: bytes,
            })
        }
    }
}

/// The packet that writes `bytes` as a generic write: a short packet of up to two bytes, a
/// long packet above that, or `None` when `bytes` is longer than a long packet carries.
pub fn generic_write(bytes: &[u8]) -> Option<Packet<'_>> {
    match bytes.len() {
        length @ 0..=2 => {
            let mut header = [0u8; 2];
            header[..length].copy_from_slice(bytes);
            Some(Packet {
                data_type: GENERIC_SHORT_WRITES[length],
                header,
                payload: &[],
            })
        }
        length => Some(Packet {
            data_type: GENERIC_LONG_WRITE,
            header: u16::try_from(length).ok()?.to_le_bytes(),
            payload: bytes,
        }),
    }
}

/// The packet for one write `step`, or `None` for a pause or a write too long to send.
pub fn packet_of(step: &Step) -> Option<Packet<'static>> {
    match *step {
        Step::Write(bytes) => dcs_write(bytes),
        Step::GenericWrite(bytes) => generic_write(bytes),
        Step::Pause(_) => None,
    }
}

/// The packet that sends the panel's DSC decoder its picture parameter set `pps` (#232).
pub fn picture_parameter_set(pps: &[u8]) -> Packet<'_> {
    Packet {
        data_type: PICTURE_PARAMETER_SET,
        header: (pps.len() as u16).to_le_bytes(),
        payload: pps,
    }
}

/// The packet that turns the panel's DSC decoding on or off (#232).
pub fn compression_mode(on: bool) -> Packet<'static> {
    Packet {
        data_type: COMPRESSION_MODE,
        header: [u8::from(on), 0],
        payload: &[],
    }
}

/// The packet that asks the panel to answer reads with at most `bytes` bytes.
pub fn maximum_return_size(bytes: u16) -> Packet<'static> {
    Packet {
        data_type: SET_MAXIMUM_RETURN_SIZE,
        header: bytes.to_le_bytes(),
        payload: &[],
    }
}

/// The packet that reads DCS register `command`, the panel answering after the bus turns
/// around.
pub fn dcs_read(command: u8) -> Packet<'static> {
    Packet {
        data_type: DCS_READ,
        header: [command, 0],
        payload: &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dcs_writes_pick_short_or_long_packets_by_length() {
        assert_eq!(dcs_write(&[]), None);
        assert_eq!(dcs_write(&[0x11]).unwrap().header, [0x11, 0]);
        let brightness = dcs_write(&[0x51, 0xff]).unwrap();
        assert_eq!(brightness.data_type, 0x15);
        assert!(!brightness.is_long());
        let long = dcs_write(&[0xb0, 1, 2]).unwrap();
        assert!(long.is_long());
        assert_eq!(long.header, [3, 0]);
        assert_eq!(long.payload, &[0xb0, 1, 2]);
        assert_eq!(generic_write(&[]).unwrap().data_type, 0x03);
        assert_eq!(generic_write(&[0xb0, 0x04]).unwrap().header, [0xb0, 0x04]);
        assert!(generic_write(&[1, 2, 3]).unwrap().is_long());
    }
}
