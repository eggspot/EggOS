//! The PMIC GLINK services (#230) a Snapdragon laptop's ADSP firmware runs on the GLINK channel
//! `PMIC_RTR_ADSP_APPS`: the USB-C port manager, which reports each port's plug (orientation,
//! the mux it set up and, in DisplayPort alternate mode, the pin assignment and hot-plug), and
//! the battery manager, which reports the battery's charge and whether line power is present.
//! Every message starts with the owning service, a type (request and response, or
//! notification) and an opcode; a port notification is acknowledged before the next is sent.

use crate::gpu::qualcomm_qmp_dp::TypeCPlug;

/// The GLINK channel the services run on.
pub const CHANNEL: &[u8] = b"PMIC_RTR_ADSP_APPS";
/// The device tree `compatible` string of the services' node, whose `connector@N` children
/// are the USB-C ports.
pub const COMPATIBLE: &[u8] = b"qcom,pmic-glink";

const OWNER_BATTERY: u32 = 32778;
const OWNER_USB_C: u32 = 32779;
const OWNER_USB_C_PORTS: u32 = 32780;
const REQUEST: u32 = 1;
const NOTIFY: u32 = 2;
const HEADER_BYTES: usize = 12;

const USB_C_WRITE: u32 = 0x15;
const USB_C_NOTIFY: u32 = 0x16;
const ALTMODE_NOTIFICATIONS_ON: u32 = 0x10;
const ALTMODE_ACKNOWLEDGE: u32 = 0x11;
const OPCODE_MASK: u32 = 0xff;
const SVID_SHIFT: u32 = 16;
const DISPLAY_PORT_SVID: u32 = 0xff01;
const PORT_NOTIFY_BYTES: usize = 32;
const PIN_ASSIGNMENT_MASK: u8 = 0x3f;
const HOT_PLUG: u8 = 1 << 6;
const HOT_PLUG_IRQ: u8 = 1 << 7;

const BATTERY_STATUS: u32 = 0x1;
const BATTERY_NOTIFICATIONS_ON: u32 = 0x4;
const BATTERY_NOTIFICATION: u32 = 0x7;
const BATTERY_INFO: u32 = 0x9;
const BATTERY_STATUS_BYTES: usize = 28;
const BATTERY_INFO_LEAST_BYTES: usize = 12;
const DISCHARGING: u32 = 1 << 0;
const CHARGING: u32 = 1 << 1;
const LINE_POWER_ONLINE: u32 = 1 << 0;
const NOTIFICATION_MASK: u32 = 0xff;
const NOTIFY_BATTERY_PROPERTY: u32 = 0x30;
const NOTIFY_USB_PROPERTY: u32 = 0x32;
const NOTIFY_BATTERY_STATUS: u32 = 0x80;
const NOTIFY_BATTERY_INFO: u32 = 0x81;
const NOTIFY_CHARGING_STATE: u32 = 0x83;

fn header(owner: u32, kind: u32, opcode: u32) -> [u8; HEADER_BYTES] {
    let mut bytes = [0u8; HEADER_BYTES];
    bytes[..4].copy_from_slice(&owner.to_le_bytes());
    bytes[4..8].copy_from_slice(&kind.to_le_bytes());
    bytes[8..].copy_from_slice(&opcode.to_le_bytes());
    bytes
}

fn message<const N: usize>(owner: u32, kind: u32, opcode: u32, words: &[u32]) -> [u8; N] {
    let mut bytes = [0u8; N];
    bytes[..HEADER_BYTES].copy_from_slice(&header(owner, kind, opcode));
    for (index, value) in words.iter().enumerate() {
        let at = HEADER_BYTES + index * 4;
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The request that turns the port manager's alternate-mode notifications on.
pub fn altmode_notifications_on() -> [u8; 24] {
    message(
        OWNER_USB_C,
        REQUEST,
        USB_C_WRITE,
        &[ALTMODE_NOTIFICATIONS_ON, 0],
    )
}

/// The acknowledgment of port `port`'s notification, after which the port manager sends the
/// next.
pub fn acknowledge_port(port: u8) -> [u8; 24] {
    message(
        OWNER_USB_C,
        REQUEST,
        USB_C_WRITE,
        &[ALTMODE_ACKNOWLEDGE, port.into()],
    )
}

/// The request that turns the battery manager's notifications on.
pub fn battery_notifications_on() -> [u8; 28] {
    message(OWNER_BATTERY, NOTIFY, BATTERY_NOTIFICATIONS_ON, &[0; 4])
}

/// The request for battery `battery`'s status.
pub fn battery_status_request(battery: u32) -> [u8; 16] {
    message(OWNER_BATTERY, REQUEST, BATTERY_STATUS, &[battery])
}

/// The request for battery `battery`'s fixed information (its capacity when full).
pub fn battery_info_request(battery: u32) -> [u8; 16] {
    message(OWNER_BATTERY, REQUEST, BATTERY_INFO, &[battery])
}

/// The mux the port manager set up on a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mux {
    Nothing,
    Usb3,
    DisplayPortFourLanes,
    Usb3AndDisplayPort,
    Tunnelling,
    Other(u8),
}

impl Mux {
    fn of(value: u8) -> Self {
        match value {
            0 => Self::Nothing,
            1 => Self::Usb3,
            2 => Self::DisplayPortFourLanes,
            3 => Self::Usb3AndDisplayPort,
            4 => Self::Tunnelling,
            other => Self::Other(other),
        }
    }
}

/// A port in DisplayPort alternate mode: the pin assignment (1 for A to 6 for F, 0 when none),
/// whether a sink asserts hot-plug and whether it raised a hot-plug interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayPortMode {
    pub pin_assignment: u8,
    pub hot_plug: bool,
    pub hot_plug_irq: bool,
}

/// What the port manager reported about one port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortReport {
    pub port: u8,
    pub reversed: Option<bool>,
    pub mux: Mux,
    pub display_port: Option<DisplayPortMode>,
}

impl PortReport {
    /// How many lanes DisplayPort has on the port: four with pin assignments C and E or the
    /// four-lane mux, two beside USB3 with D and F.
    pub fn display_port_lanes(&self) -> Option<u32> {
        let mode = self.display_port?;
        match (self.mux, mode.pin_assignment) {
            (Mux::DisplayPortFourLanes, _) => Some(4),
            (Mux::Usb3AndDisplayPort, _) => Some(2),
            (_, 3 | 5) => Some(4),
            (_, 4 | 6) => Some(2),
            _ => None,
        }
    }

    /// The plug as the DisplayPort PHY takes it, when the port is in DisplayPort mode.
    pub fn plug(&self) -> Option<TypeCPlug> {
        Some(TypeCPlug {
            reversed: self.reversed.unwrap_or(false),
            lanes: self.display_port_lanes()?,
        })
    }
}

/// The battery's status: its state, its charge in mWh (or mAh), the rate it charges or
/// discharges at, its voltage in mV, whether line power is present, what charges it (1 AC,
/// 2 USB, 3 wireless) and its temperature as the firmware gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryStatus {
    pub discharging: bool,
    pub charging: bool,
    pub charge: u32,
    pub rate: u32,
    pub voltage_mv: u32,
    pub line_power: bool,
    pub charging_source: u32,
    pub temperature: u32,
}

impl BatteryStatus {
    /// The charge in percent of `full`, the battery's capacity when full.
    pub fn percent(&self, full: u32) -> Option<u8> {
        if full == 0 {
            return None;
        }
        let percent = u64::from(self.charge) * 100 / u64::from(full);
        Some(percent.min(100) as u8)
    }
}

/// A message from the services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report {
    /// A port's plug changed.
    Port(PortReport),
    /// The port manager took a request.
    PortRequestTaken,
    /// The battery's status, as asked for.
    BatteryStatus(BatteryStatus),
    /// The battery's capacity when full, in the unit its status uses.
    BatteryFull(u32),
    /// Something about the battery or line power changed: ask for the status again.
    BatteryChanged,
    /// A message for a service or of a kind this driver does not use.
    Other,
}

fn port_report(opcode: u32, bytes: &[u8]) -> Option<Report> {
    if bytes.len() != PORT_NOTIFY_BYTES {
        return None;
    }
    let svid = opcode >> SVID_SHIFT;
    let extended = bytes[HEADER_BYTES + 8];
    let display_port = (svid == DISPLAY_PORT_SVID).then_some(DisplayPortMode {
        pin_assignment: extended & PIN_ASSIGNMENT_MASK,
        hot_plug: extended & HOT_PLUG != 0,
        hot_plug_irq: extended & HOT_PLUG_IRQ != 0,
    });
    Some(Report::Port(PortReport {
        port: bytes[HEADER_BYTES],
        reversed: match bytes[HEADER_BYTES + 1] {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        mux: Mux::of(bytes[HEADER_BYTES + 2]),
        display_port,
    }))
}

fn battery_report(opcode: u32, payload: &[u8]) -> Option<Report> {
    match opcode {
        BATTERY_STATUS if payload.len() == BATTERY_STATUS_BYTES => {
            let state = word(payload, 0)?;
            Some(Report::BatteryStatus(BatteryStatus {
                discharging: state & DISCHARGING != 0,
                charging: state & CHARGING != 0,
                charge: word(payload, 4)?,
                rate: word(payload, 8)?,
                voltage_mv: word(payload, 12)?,
                line_power: word(payload, 16)? & LINE_POWER_ONLINE != 0,
                charging_source: word(payload, 20)?,
                temperature: word(payload, 24)?,
            }))
        }
        BATTERY_INFO if payload.len() >= BATTERY_INFO_LEAST_BYTES => {
            Some(Report::BatteryFull(word(payload, 8)?))
        }
        BATTERY_NOTIFICATION => match word(payload, 0)? & NOTIFICATION_MASK {
            NOTIFY_BATTERY_PROPERTY
            | NOTIFY_USB_PROPERTY
            | NOTIFY_BATTERY_STATUS
            | NOTIFY_BATTERY_INFO
            | NOTIFY_CHARGING_STATE => Some(Report::BatteryChanged),
            _ => Some(Report::Other),
        },
        _ => Some(Report::Other),
    }
}

/// What a message from the services says, or `None` when it is malformed.
pub fn parse(bytes: &[u8]) -> Option<Report> {
    let owner = word(bytes, 0)?;
    let opcode = word(bytes, 8)?;
    let payload = &bytes[HEADER_BYTES..];
    match owner {
        OWNER_USB_C | OWNER_USB_C_PORTS => match opcode & OPCODE_MASK {
            USB_C_NOTIFY => port_report(opcode, bytes),
            USB_C_WRITE => Some(Report::PortRequestTaken),
            _ => Some(Report::Other),
        },
        OWNER_BATTERY => battery_report(opcode, payload),
        _ => Some(Report::Other),
    }
}

/// The node of the DisplayPort PHY behind USB-C connector `connector` (a `connector@N` child
/// of the services' node): where the endpoint of its SuperSpeed port (`port@1`) leads, up to
/// the first node with a `compatible`.
pub fn connector_phy(tree: &dyn crate::device_tree::Tree, connector: usize) -> Option<usize> {
    let endpoint = tree
        .child(connector, b"ports")
        .and_then(|ports| tree.child(ports, b"port@1"))
        .and_then(|port| tree.child(port, b"endpoint"))?;
    let mut node = crate::device_tree::follow(tree, endpoint, b"remote-endpoint")?;
    while tree.property(node, b"compatible").is_none() {
        node = tree.parent(node)?;
    }
    Some(node)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn notify(svid: u32, port: u8, orientation: u8, mux: u8, extended: u8) -> Vec<u8> {
        let mut bytes = header(OWNER_USB_C, NOTIFY, USB_C_NOTIFY | (svid << SVID_SHIFT)).to_vec();
        bytes.extend_from_slice(&[port, orientation, mux, 0]);
        bytes.extend_from_slice(&[0x40, 0x04, 0x01, 0xff]);
        bytes.push(extended);
        bytes.resize(PORT_NOTIFY_BYTES, 0);
        bytes
    }

    #[test]
    fn a_display_port_notification_gives_the_plug_and_hot_plug() {
        let Some(Report::Port(report)) = parse(&notify(0xff01, 1, 1, 3, 4 | HOT_PLUG)) else {
            panic!("not a port report");
        };
        assert_eq!(report.port, 1);
        assert!(report.display_port.unwrap().hot_plug);
        assert_eq!(
            report.plug(),
            Some(TypeCPlug {
                reversed: true,
                lanes: 2,
            })
        );
        let Some(Report::Port(usb)) = parse(&notify(0, 0, 0, 1, 0)) else {
            panic!("not a port report");
        };
        assert_eq!(usb.plug(), None);
        assert_eq!(parse(&notify(0xff01, 0, 0, 2, 3)[..20]), None);
        assert_eq!(altmode_notifications_on()[12..16], 0x10u32.to_le_bytes());
        assert_eq!(acknowledge_port(2)[16..20], 2u32.to_le_bytes());
    }

    #[test]
    fn the_battery_status_gives_its_charge_and_line_power() {
        let mut bytes = header(OWNER_BATTERY, REQUEST, BATTERY_STATUS).to_vec();
        for value in [CHARGING, 30_000, 5_000, 12_100, LINE_POWER_ONLINE, 2, 300] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let Some(Report::BatteryStatus(status)) = parse(&bytes) else {
            panic!("not a battery status");
        };
        assert!(status.charging && status.line_power && !status.discharging);
        assert_eq!(status.percent(60_000), Some(50));
        assert_eq!(status.percent(0), None);
        let mut notification = header(OWNER_BATTERY, NOTIFY, BATTERY_NOTIFICATION).to_vec();
        notification.extend_from_slice(&0x83u32.to_le_bytes());
        assert_eq!(parse(&notification), Some(Report::BatteryChanged));
        assert_eq!(battery_status_request(0)[8..12], 1u32.to_le_bytes());
    }
}
