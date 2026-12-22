//! USB Type-C's connector interface (UCSI) over PMIC GLINK (#235), as the ADSP's USB-C manager
//! offers it on Snapdragon laptops. The ADSP keeps the UCSI data structure (version, CCI,
//! control, message in and out); the application processor writes the control word with a
//! write-buffer request, hears a notification when the manager's CCI changed, and reads the
//! whole structure back with a read-buffer request.
//!
//! [`Ucsi`] drives the start-up a connector interface needs (reset, capabilities, every
//! notification on, each connector's status) and then follows the connectors: on a connector
//! change it asks that connector's status and acknowledges the change. Each command waits for
//! the CCI's command-complete before the next, and each completion is acknowledged.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

const OWNER_USB_C: u32 = 32779;
const REQUEST: u32 = 1;
const READ_BUFFER: u32 = 0x11;
const WRITE_BUFFER: u32 = 0x12;
const NOTIFY: u32 = 0x13;
const HEADER_BYTES: usize = 12;
const BUFFER_BYTES: usize = 48;
const CCI: usize = 4;
const CONTROL: usize = 8;
const MESSAGE_IN: usize = 16;
const CONNECTOR_SHIFT: u32 = 1;
const CONNECTOR_MASK: u32 = 0x7f;
const RESET_COMPLETE: u32 = 1 << 27;
const NOT_SUPPORTED: u32 = 1 << 25;
const ACKNOWLEDGE_COMPLETE: u32 = 1 << 29;
const COMMAND_FAILED: u32 = 1 << 30;
const COMMAND_COMPLETE: u32 = 1 << 31;
const PPM_RESET: u64 = 0x01;
const ACKNOWLEDGE: u64 = 0x04;
const SET_NOTIFICATIONS: u64 = 0x05;
const GET_CAPABILITY: u64 = 0x06;
const GET_CONNECTOR_STATUS: u64 = 0x12;
const CONNECTOR_NUMBER_SHIFT: u32 = 16;
const ACKNOWLEDGE_CONNECTOR_CHANGE: u64 = 1 << 16;
const ACKNOWLEDGE_COMMAND: u64 = 1 << 17;
const ALL_NOTIFICATIONS: u64 = 0xdbe7_0000;
const CONNECTORS_AT: usize = 4;
const POWER_MODE_SHIFT: u32 = 16;
const CONNECTED: u32 = 1 << 19;
const PROVIDING_POWER: u32 = 1 << 20;
const PARTNER_TYPE_SHIFT: u32 = 29;

/// The most connectors followed.
pub const MOST_CONNECTORS: usize = 4;

/// Who is plugged into a connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Partner {
    Nothing,
    /// A host or charger: the laptop is the USB device.
    Host,
    /// A USB device: the laptop is the USB host.
    Device,
    /// A powered cable with nothing at its far end.
    Cable,
    /// A debug or audio adapter accessory.
    Accessory,
}

/// What the power lines carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerMode {
    None,
    /// USB's default current.
    Default,
    /// Battery Charging 1.2.
    BatteryCharging,
    /// A USB Power Delivery contract.
    PowerDelivery,
    /// Type-C current at 1.5 A.
    TypeC1_5A,
    /// Type-C current at 3 A.
    TypeC3A,
}

/// One connector's state, from its last status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectorStatus {
    pub connected: bool,
    /// Whether the laptop gives power on it (source), rather than takes it (sink).
    pub providing_power: bool,
    pub partner: Partner,
    pub power_mode: PowerMode,
}

impl ConnectorStatus {
    /// Whether the laptop is the USB host on it.
    pub fn is_host(&self) -> bool {
        self.connected && self.partner != Partner::Host
    }

    fn parse(message_in: &[u8]) -> Option<Self> {
        let word = u32::from_le_bytes(message_in.get(..4)?.try_into().ok()?);
        let partner = match word >> PARTNER_TYPE_SHIFT {
            1 => Partner::Host,
            2 | 4 => Partner::Device,
            3 => Partner::Cable,
            5 | 6 => Partner::Accessory,
            _ => Partner::Nothing,
        };
        let power_mode = match word >> POWER_MODE_SHIFT & 0x7 {
            1 => PowerMode::Default,
            2 => PowerMode::BatteryCharging,
            3 => PowerMode::PowerDelivery,
            4 => PowerMode::TypeC1_5A,
            5 => PowerMode::TypeC3A,
            _ => PowerMode::None,
        };
        let connected = word & CONNECTED != 0;
        Some(Self {
            connected,
            providing_power: connected && word & PROVIDING_POWER != 0,
            partner: if connected { partner } else { Partner::Nothing },
            power_mode,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Reset,
    Capability,
    Notifications,
    Status(u8),
    Acknowledge { change: bool },
}

impl Command {
    fn control(self) -> u64 {
        match self {
            Self::Reset => PPM_RESET,
            Self::Capability => GET_CAPABILITY,
            Self::Notifications => SET_NOTIFICATIONS | ALL_NOTIFICATIONS,
            Self::Status(connector) => {
                GET_CONNECTOR_STATUS | u64::from(connector) << CONNECTOR_NUMBER_SHIFT
            }
            Self::Acknowledge { change } => {
                let what = if change {
                    ACKNOWLEDGE_CONNECTOR_CHANGE | ACKNOWLEDGE_COMMAND
                } else {
                    ACKNOWLEDGE_COMMAND
                };
                ACKNOWLEDGE | what
            }
        }
    }
}

fn header(opcode: u32) -> [u8; HEADER_BYTES] {
    let mut bytes = [0u8; HEADER_BYTES];
    for (index, word) in [OWNER_USB_C, REQUEST, opcode].into_iter().enumerate() {
        bytes[4 * index..4 * index + 4].copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

fn read_request() -> Vec<u8> {
    header(READ_BUFFER).to_vec()
}

fn write_request(control: u64) -> Vec<u8> {
    let mut message = header(WRITE_BUFFER).to_vec();
    let mut buffer = [0u8; BUFFER_BYTES];
    buffer[CONTROL..CONTROL + 8].copy_from_slice(&control.to_le_bytes());
    message.extend_from_slice(&buffer);
    message.extend_from_slice(&0u32.to_le_bytes());
    message
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The connector interface's state and the connectors it follows.
#[derive(Debug, Default)]
pub struct Ucsi {
    in_flight: Option<Command>,
    queued: VecDeque<Command>,
    connectors: u8,
    pub statuses: [Option<ConnectorStatus>; MOST_CONNECTORS],
    changed: bool,
    reported: u32,
}

impl Ucsi {
    /// The messages that start the interface: a reset.
    pub fn start(&mut self) -> Vec<Vec<u8>> {
        *self = Self::default();
        self.issue(Command::Reset)
    }

    /// Whether a connector's status changed since the last call.
    pub fn take_changed(&mut self) -> bool {
        core::mem::take(&mut self.changed)
    }

    fn issue(&mut self, command: Command) -> Vec<Vec<u8>> {
        if self.in_flight.is_some() {
            self.queued.push_back(command);
            return Vec::new();
        }
        self.in_flight = Some(command);
        alloc::vec![write_request(command.control())]
    }

    fn next(&mut self) -> Vec<Vec<u8>> {
        self.in_flight = None;
        match self.queued.pop_front() {
            Some(command) => self.issue(command),
            None => Vec::new(),
        }
    }

    /// Takes `message` from the PMIC GLINK channel: the messages to send in answer, or `None`
    /// when it is not a UCSI message.
    pub fn on_message(&mut self, message: &[u8]) -> Option<Vec<Vec<u8>>> {
        if word(message, 0)? != OWNER_USB_C {
            return None;
        }
        match word(message, 8)? {
            NOTIFY => Some(alloc::vec![read_request()]),
            WRITE_BUFFER => Some(Vec::new()),
            READ_BUFFER => Some(self.on_buffer(message.get(HEADER_BYTES..)?)),
            _ => None,
        }
    }

    fn on_buffer(&mut self, buffer: &[u8]) -> Vec<Vec<u8>> {
        let Some(cci) = word(buffer, CCI) else {
            return Vec::new();
        };
        let message_in = buffer.get(MESSAGE_IN..).unwrap_or(&[]);
        let connector = (cci >> CONNECTOR_SHIFT & CONNECTOR_MASK) as u8;
        let reports_change = connector != 0 && usize::from(connector) <= MOST_CONNECTORS;
        if reports_change {
            self.reported |= 1 << connector;
        }
        let mut out = self.on_completion(cci, message_in);
        if reports_change && self.reported & 1 << connector != 0 {
            let status = Command::Status(connector);
            if self.in_flight != Some(status) && !self.queued.contains(&status) {
                out.extend(self.issue(status));
            }
        }
        out
    }

    fn on_completion(&mut self, cci: u32, message_in: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let completed = match self.in_flight {
            Some(Command::Reset) => cci & RESET_COMPLETE != 0,
            Some(Command::Acknowledge { .. }) => cci & ACKNOWLEDGE_COMPLETE != 0,
            Some(_) => cci & COMMAND_COMPLETE != 0,
            None => false,
        };
        if !completed {
            return out;
        }
        let message_in = match cci & (COMMAND_FAILED | NOT_SUPPORTED) {
            0 => message_in,
            _ => &[],
        };
        match self.in_flight {
            Some(Command::Reset) => {
                self.in_flight = None;
                out.extend(self.issue(Command::Capability));
            }
            Some(Command::Capability) => {
                self.connectors = message_in
                    .get(CONNECTORS_AT)
                    .copied()
                    .unwrap_or(0)
                    .min(MOST_CONNECTORS as u8);
                self.in_flight = None;
                out.extend(self.issue(Command::Acknowledge { change: false }));
                self.queued.push_back(Command::Notifications);
                for connector in 1..=self.connectors {
                    self.queued.push_back(Command::Status(connector));
                }
            }
            Some(Command::Status(connector)) => {
                if let Some(status) = ConnectorStatus::parse(message_in) {
                    let slot = &mut self.statuses[usize::from(connector - 1)];
                    if *slot != Some(status) {
                        self.changed = true;
                    }
                    *slot = Some(status);
                }
                self.in_flight = None;
                let change = self.reported & 1 << connector != 0;
                self.reported &= !(1 << connector);
                out.extend(self.issue(Command::Acknowledge { change }));
            }
            Some(Command::Notifications) => {
                self.in_flight = None;
                out.extend(self.issue(Command::Acknowledge { change: false }));
            }
            Some(Command::Acknowledge { .. }) | None => out.extend(self.next()),
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn read_answer(cci: u32, message_in: &[u8]) -> Vec<u8> {
        let mut message = Vec::new();
        for value in [OWNER_USB_C, REQUEST, READ_BUFFER] {
            message.extend_from_slice(&value.to_le_bytes());
        }
        let mut buffer = [0u8; BUFFER_BYTES];
        buffer[CCI..CCI + 4].copy_from_slice(&cci.to_le_bytes());
        buffer[MESSAGE_IN..MESSAGE_IN + message_in.len()].copy_from_slice(message_in);
        message.extend_from_slice(&buffer);
        message.extend_from_slice(&0u32.to_le_bytes());
        message
    }

    fn control_of(message: &[u8]) -> u64 {
        u64::from_le_bytes(
            message[HEADER_BYTES + CONTROL..HEADER_BYTES + CONTROL + 8]
                .try_into()
                .unwrap(),
        )
    }

    #[test]
    fn start_up_resets_reads_capabilities_then_follows_a_plugged_device() {
        let mut ucsi = Ucsi::default();
        let sent = ucsi.start();
        assert_eq!(control_of(&sent[0]), PPM_RESET);
        let mut notify = Vec::new();
        for value in [OWNER_USB_C, 2, NOTIFY, 0, 0, 0] {
            notify.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(ucsi.on_message(&notify).unwrap(), vec![read_request()]);
        let sent = ucsi.on_message(&read_answer(RESET_COMPLETE, &[])).unwrap();
        assert_eq!(control_of(&sent[0]), GET_CAPABILITY);
        let capability = [0, 0, 0, 0, 2];
        let sent = ucsi
            .on_message(&read_answer(COMMAND_COMPLETE, &capability))
            .unwrap();
        assert_eq!(control_of(&sent[0]), ACKNOWLEDGE | ACKNOWLEDGE_COMMAND);
        let sent = ucsi
            .on_message(&read_answer(ACKNOWLEDGE_COMPLETE, &[]))
            .unwrap();
        assert_eq!(control_of(&sent[0]), SET_NOTIFICATIONS | ALL_NOTIFICATIONS);
        let sent = ucsi
            .on_message(&read_answer(COMMAND_COMPLETE, &[]))
            .unwrap();
        assert_eq!(control_of(&sent[0]), ACKNOWLEDGE | ACKNOWLEDGE_COMMAND);
        let sent = ucsi
            .on_message(&read_answer(ACKNOWLEDGE_COMPLETE, &[]))
            .unwrap();
        assert_eq!(control_of(&sent[0]), GET_CONNECTOR_STATUS | 1 << 16);
        let status =
            (2u32 << PARTNER_TYPE_SHIFT | PROVIDING_POWER | CONNECTED | 5 << 16).to_le_bytes();
        let sent = ucsi
            .on_message(&read_answer(COMMAND_COMPLETE, &status))
            .unwrap();
        assert_eq!(control_of(&sent[0]), ACKNOWLEDGE | ACKNOWLEDGE_COMMAND);
        let first = ucsi.statuses[0].unwrap();
        assert!(first.connected && first.providing_power && first.is_host());
        assert_eq!(
            (first.partner, first.power_mode),
            (Partner::Device, PowerMode::TypeC3A)
        );
        assert!(ucsi.take_changed());
        assert!(!ucsi.take_changed());
    }

    fn following(connectors: u8) -> Ucsi {
        Ucsi {
            connectors,
            ..Ucsi::default()
        }
    }

    #[test]
    fn a_reported_change_is_read_then_acknowledged_with_its_command() {
        let mut ucsi = following(2);
        let changed = 2 << CONNECTOR_SHIFT;
        let sent = ucsi.on_message(&read_answer(changed, &[])).unwrap();
        assert_eq!(control_of(&sent[0]), GET_CONNECTOR_STATUS | 2 << 16);
        let cable_with_device = (4u32 << PARTNER_TYPE_SHIFT | CONNECTED).to_le_bytes();
        let answer = read_answer(changed | COMMAND_COMPLETE, &cable_with_device);
        let sent = ucsi.on_message(&answer).unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            control_of(&sent[0]),
            ACKNOWLEDGE | ACKNOWLEDGE_CONNECTOR_CHANGE | ACKNOWLEDGE_COMMAND
        );
        assert_eq!(ucsi.statuses[1].unwrap().partner, Partner::Device);
    }

    #[test]
    fn a_failed_command_changes_no_status_and_is_acknowledged() {
        let mut ucsi = following(1);
        ucsi.on_message(&read_answer(1 << CONNECTOR_SHIFT, &[]));
        let failed = COMMAND_COMPLETE | COMMAND_FAILED;
        let sent = ucsi.on_message(&read_answer(failed, &[0xff; 9])).unwrap();
        assert_eq!(control_of(&sent[0]) & 0xff, ACKNOWLEDGE);
        assert_eq!(ucsi.statuses[0], None);
    }
}
