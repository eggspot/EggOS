//! Intel's Video BIOS Table (VBT), which the firmware leaves in the ACPI OpRegion: how each
//! digital port of the board is wired. The OpRegion's physical address is in the GPU's PCI
//! configuration space (`ASLS`); its 8 KiB hold the VBT at 4 KiB in, or name a VBT of their own
//! (`RVDA`, an address from OpRegion 2.0, an offset from the OpRegion from 2.1). The VBT's BIOS
//! data block lists child devices; each names its port, whether its lanes are reversed on the
//! board, and whether a Type-C port carries USB-C or Thunderbolt, a Type-C port with neither
//! being a legacy connector wired straight to the PHY. Places and layouts are from Intel's
//! MIT-licensed i915 driver (`INTEL-NOTICE.md`).

/// The PCI configuration register holding the OpRegion's physical address (`ASLS`).
pub const OPREGION_ADDRESS_REGISTER: u16 = 0xfc;
/// The OpRegion's bytes.
pub const OPREGION_BYTES: u64 = 8 << 10;
/// The most bytes of a VBT outside the OpRegion this driver reads.
pub const LARGEST_VBT: u64 = 64 << 10;
/// The most ports a VBT describes here: A to I.
pub const MOST_PORTS: usize = 9;

const OPREGION_SIGNATURE: &[u8; 16] = b"IntelGraphicsMem";
const VERSION_MINOR: usize = 22;
const VERSION_MAJOR: usize = 23;
const MAILBOXES: usize = 88;
const MAILBOX_ASLE: u32 = 1 << 2;
const MAILBOX_ASLE_EXTENDED: u32 = 1 << 4;
const ASLE_RVDA: usize = 0x3ba;
const ASLE_RVDS: usize = 0x3c2;
const VBT_INSIDE: usize = 0x400;
const ASLE_EXTENDED: usize = 0x1c00;
const VBT_SIGNATURE: &[u8; 4] = b"$VBT";
const VBT_SIZE: usize = 24;
const VBT_BDB_OFFSET: usize = 28;
const BDB_SIGNATURE: &[u8; 16] = b"BIOS_DATA_BLOCK ";
const BDB_VERSION: usize = 16;
const BDB_HEADER_SIZE: usize = 18;
const BDB_SIZE: usize = 20;
const GENERAL_DEFINITIONS: u8 = 2;
const MIPI_SEQUENCE: u8 = 53;
const CHILD_SIZE_AT: usize = 4;
const CHILDREN_AT: usize = 5;
const CHILD_DEVICE_TYPE: usize = 2;
const CHILD_DVO_PORT: usize = 16;
const CHILD_FLAGS: usize = 23;
const CHILD_SUPPORT: usize = 24;
const CHILD_TYPE_C_FLAGS: usize = 33;
const LANE_REVERSAL: u8 = 1 << 1;
const HDMI_SUPPORT: u8 = 1;
const DP_SUPPORT: u8 = 1 << 1;
const USB_TYPE_C: u8 = 1;
const THUNDERBOLT: u8 = 1 << 1;
const LANE_REVERSAL_SINCE: u16 = 184;
const SUPPORT_SINCE: u16 = 158;
const USB_TYPE_C_SINCE: u16 = 195;
const THUNDERBOLT_SINCE: u16 = 209;
const DEVICE_TYPE_DISPLAY_PORT_OUTPUT: u16 = 1 << 2;

/// Where an OpRegion keeps its VBT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VbtPlace {
    /// Inside the OpRegion: from this offset, at most this many bytes.
    Inside { offset: usize, bytes: usize },
    /// Outside it: at this physical address, this many bytes.
    Outside { physical: u64, bytes: u64 },
}

/// Where the OpRegion in `opregion` (its first [`OPREGION_BYTES`], found at `physical`)
/// keeps its VBT; `None` when it is no OpRegion.
pub fn vbt_place(opregion: &[u8], physical: u64) -> Option<VbtPlace> {
    if opregion.get(..16)? != OPREGION_SIGNATURE {
        return None;
    }
    let mailboxes = u32::from_le_bytes(opregion.get(MAILBOXES..MAILBOXES + 4)?.try_into().ok()?);
    let (major, minor) = (*opregion.get(VERSION_MAJOR)?, *opregion.get(VERSION_MINOR)?);
    if major >= 2 && mailboxes & MAILBOX_ASLE != 0 {
        let rvda = u64::from_le_bytes(opregion.get(ASLE_RVDA..ASLE_RVDA + 8)?.try_into().ok()?);
        let rvds = u32::from_le_bytes(opregion.get(ASLE_RVDS..ASLE_RVDS + 4)?.try_into().ok()?);
        if rvda != 0 && rvds != 0 {
            let at = match major > 2 || minor >= 1 {
                true => physical.checked_add(rvda)?,
                false => rvda,
            };
            return Some(VbtPlace::Outside {
                physical: at,
                bytes: u64::from(rvds).min(LARGEST_VBT),
            });
        }
    }
    let end = match mailboxes & MAILBOX_ASLE_EXTENDED != 0 {
        true => ASLE_EXTENDED,
        false => OPREGION_BYTES as usize,
    };
    Some(VbtPlace::Inside {
        offset: VBT_INSIDE,
        bytes: end - VBT_INSIDE,
    })
}

/// How the board wires one digital port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PortWiring {
    /// Whether the board routes the port's lanes in reverse order.
    pub lane_reversal: bool,
    /// Whether the port carries USB-C (DisplayPort alternate mode).
    pub usb_type_c: bool,
    /// Whether the port carries Thunderbolt.
    pub thunderbolt: bool,
    pub hdmi: bool,
    pub display_port: bool,
}

impl PortWiring {
    /// Whether a Type-C port is a legacy connector: a DisplayPort or HDMI socket wired straight
    /// to the PHY, neither USB-C nor Thunderbolt.
    pub fn legacy_type_c(&self) -> bool {
        !self.usb_type_c && !self.thunderbolt
    }
}

/// The board's wiring, a port each (port A first); `None` for a port the VBT does not name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Wiring {
    pub ports: [Option<PortWiring>; MOST_PORTS],
}

/// How VBT port names map to the engine's ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortNames {
    /// Each name its own port: A is port A, F is port F.
    Direct,
    /// Display 13 and later: F to I are the Type-C ports from port D, and D and E come after.
    TypeCFirst,
}

fn port_of(dvo_port: u8, names: PortNames) -> Option<usize> {
    let letter = match dvo_port {
        0 | 10 => 0,
        1 | 7 => 1,
        2 | 8 => 2,
        3 | 9 => 3,
        11 | 12 | 6 => 4,
        13 | 14 => 5,
        15 | 16 => 6,
        17 | 18 => 7,
        19 | 20 => 8,
        _ => return None,
    };
    Some(match (names, letter) {
        (PortNames::Direct, letter) => letter,
        (PortNames::TypeCFirst, 0..=2) => letter,
        (PortNames::TypeCFirst, 3 | 4) => letter + 4,
        (PortNames::TypeCFirst, letter) => letter - 2,
    })
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn block(bdb: &[u8], wanted: u8) -> Option<&[u8]> {
    let total = usize::from(read_u16(bdb, BDB_SIZE)?).min(bdb.len());
    let mut at = usize::from(read_u16(bdb, BDB_HEADER_SIZE)?);
    while at + 3 < total {
        let id = bdb[at];
        let size = match id == MIPI_SEQUENCE && bdb.get(at + 3).is_some_and(|&v| v >= 3) {
            true => read_u32(bdb, at + 4)? as usize,
            false => usize::from(read_u16(bdb, at + 1)?),
        };
        at += 3;
        let data = bdb.get(at..at.checked_add(size)?.min(total))?;
        if at + size > total {
            return None;
        }
        if id == wanted {
            return Some(data);
        }
        at += size;
    }
    None
}

/// The board's wiring as the VBT in `vbt` says, its port names read as `names`.
pub fn wiring(vbt: &[u8], names: PortNames) -> Option<Wiring> {
    if vbt.get(..4)? != VBT_SIGNATURE {
        return None;
    }
    let size = usize::from(read_u16(vbt, VBT_SIZE)?).min(vbt.len());
    let bdb_at = read_u32(vbt, VBT_BDB_OFFSET)? as usize;
    let bdb = vbt.get(bdb_at..size)?;
    if bdb.get(..16)? != BDB_SIGNATURE {
        return None;
    }
    let version = read_u16(bdb, BDB_VERSION)?;
    let definitions = block(bdb, GENERAL_DEFINITIONS)?;
    let child_size = usize::from(*definitions.get(CHILD_SIZE_AT)?);
    if child_size <= CHILD_SUPPORT {
        return None;
    }
    let mut wiring = Wiring::default();
    for child in definitions.get(CHILDREN_AT..)?.chunks_exact(child_size) {
        let device_type = read_u16(child, CHILD_DEVICE_TYPE)?;
        if device_type == 0 {
            continue;
        }
        let Some(port) = port_of(child[CHILD_DVO_PORT], names) else {
            continue;
        };
        let flags = child[CHILD_FLAGS];
        let support = child[CHILD_SUPPORT];
        let type_c = child.get(CHILD_TYPE_C_FLAGS).copied().unwrap_or(0);
        let since = |first: u16| version >= first;
        wiring.ports[port] = Some(PortWiring {
            lane_reversal: since(LANE_REVERSAL_SINCE) && flags & LANE_REVERSAL != 0,
            usb_type_c: since(USB_TYPE_C_SINCE) && type_c & USB_TYPE_C != 0,
            thunderbolt: since(THUNDERBOLT_SINCE) && type_c & THUNDERBOLT != 0,
            hdmi: since(SUPPORT_SINCE) && support & HDMI_SUPPORT != 0,
            display_port: match since(SUPPORT_SINCE) {
                true => support & DP_SUPPORT != 0,
                false => device_type & DEVICE_TYPE_DISPLAY_PORT_OUTPUT != 0,
            },
        });
    }
    Some(wiring)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn child(dvo_port: u8, flags: u8, type_c: u8) -> Vec<u8> {
        let mut child = vec![0u8; 38];
        child[CHILD_DEVICE_TYPE] = 0xc6;
        child[CHILD_DEVICE_TYPE + 1] = 0x68;
        child[CHILD_DVO_PORT] = dvo_port;
        child[CHILD_FLAGS] = flags;
        child[CHILD_SUPPORT] = DP_SUPPORT;
        child[CHILD_TYPE_C_FLAGS] = type_c;
        child
    }

    fn vbt(children: &[Vec<u8>], version: u16) -> Vec<u8> {
        let mut definitions = vec![0u8, 0, 0, 0, 38];
        for one in children {
            definitions.extend_from_slice(one);
        }
        let mut bdb = BDB_SIGNATURE.to_vec();
        bdb.extend_from_slice(&version.to_le_bytes());
        bdb.extend_from_slice(&22u16.to_le_bytes());
        let size_at = bdb.len();
        bdb.extend_from_slice(&0u16.to_le_bytes());
        bdb.push(MIPI_SEQUENCE);
        bdb.extend_from_slice(&5u16.to_le_bytes());
        bdb.extend_from_slice(&[3, 5, 0, 0, 0]);
        bdb.push(GENERAL_DEFINITIONS);
        bdb.extend_from_slice(&(definitions.len() as u16).to_le_bytes());
        bdb.extend_from_slice(&definitions);
        let bdb_size = bdb.len() as u16;
        bdb[size_at..size_at + 2].copy_from_slice(&bdb_size.to_le_bytes());
        let mut out = b"$VBT TIGERLAKE      ".to_vec();
        out.extend_from_slice(&[0; 28]);
        let total = (48 + bdb.len()) as u16;
        out[VBT_SIZE..VBT_SIZE + 2].copy_from_slice(&total.to_le_bytes());
        out[VBT_BDB_OFFSET..VBT_BDB_OFFSET + 4].copy_from_slice(&48u32.to_le_bytes());
        out.extend_from_slice(&bdb);
        out
    }

    #[test]
    fn children_name_their_ports_reversal_and_type_c_kind() {
        let bytes = vbt(
            &[
                child(10, 0, 0),
                child(13, LANE_REVERSAL, USB_TYPE_C | THUNDERBOLT),
                child(15, 0, 0),
                child(9, LANE_REVERSAL, 0),
            ],
            240,
        );
        let wiring = wiring(&bytes, PortNames::TypeCFirst).unwrap();
        let port_a = wiring.ports[0].unwrap();
        assert!(!port_a.lane_reversal && port_a.display_port);
        let first_type_c = wiring.ports[3].unwrap();
        assert!(first_type_c.lane_reversal && first_type_c.thunderbolt);
        assert!(!first_type_c.legacy_type_c());
        assert!(wiring.ports[4].unwrap().legacy_type_c());
        assert!(wiring.ports[7].unwrap().lane_reversal);
        let direct = super::wiring(&bytes, PortNames::Direct).unwrap();
        assert!(direct.ports[5].unwrap().usb_type_c);
        assert!(direct.ports[3].unwrap().lane_reversal);
    }

    #[test]
    fn older_vbts_say_nothing_of_reversal_or_type_c() {
        let bytes = vbt(&[child(13, LANE_REVERSAL, USB_TYPE_C)], 180);
        let port = wiring(&bytes, PortNames::Direct).unwrap().ports[5].unwrap();
        assert!(!port.lane_reversal && !port.usb_type_c && port.legacy_type_c());
        assert_eq!(wiring(&bytes[1..], PortNames::Direct), None);
    }

    #[test]
    fn an_opregion_names_its_vbt_inside_or_at_its_rvda() {
        let mut opregion = vec![0u8; OPREGION_BYTES as usize];
        opregion[..16].copy_from_slice(OPREGION_SIGNATURE);
        assert_eq!(
            vbt_place(&opregion, 0x7000_0000),
            Some(VbtPlace::Inside {
                offset: 0x400,
                bytes: 0x1c00
            })
        );
        opregion[MAILBOXES] = (MAILBOX_ASLE | MAILBOX_ASLE_EXTENDED) as u8;
        opregion[VERSION_MAJOR] = 2;
        opregion[VERSION_MINOR] = 1;
        opregion[ASLE_RVDA..ASLE_RVDA + 8].copy_from_slice(&0x2000u64.to_le_bytes());
        opregion[ASLE_RVDS..ASLE_RVDS + 4].copy_from_slice(&0x1800u32.to_le_bytes());
        assert_eq!(
            vbt_place(&opregion, 0x7000_0000),
            Some(VbtPlace::Outside {
                physical: 0x7000_2000,
                bytes: 0x1800
            })
        );
        opregion[0] = b'X';
        assert_eq!(vbt_place(&opregion, 0), None);
    }
}
