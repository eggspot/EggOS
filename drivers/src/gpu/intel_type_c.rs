//! Intel's Type-C ports on display 12 and 13 (D525): ports D to I, whose PHY the display shares
//! with USB and Thunderbolt. The Flexible IO Adapter (FIA, up to three, two ports each when
//! modular) says per port whether a DisplayPort alternate mode or a Thunderbolt sink is live,
//! which PHY lanes DisplayPort got and the pin assignment; the display takes the PHY from the
//! IOM firmware once it says the PHY is ready. Tiger Lake keeps the PHY from its TC-cold power
//! state through a PCODE request and hands ownership through the FIA; Alder Lake-P and Raptor
//! Lake-P report readiness through the TCSS and take ownership in the port's `DDI_BUF_CTL`, and
//! leave TC-cold while the port's AUX power well is on. Meteor Lake (display 14, D528) says what
//! is live in its PICA interrupt status, powers the TCSS and takes ownership in the port's
//! `PORT_BUF_CTL1`, and leaves TC-cold while the AUX channel's own power request is set.
//! Register places are from Intel's
//! MIT-licensed i915 driver (`INTEL-NOTICE.md`).

use crate::io::RegisterIo;

/// The DDI index of the first Type-C port, port D.
pub const FIRST_PORT: usize = 3;
/// The Type-C ports display 12 has at most.
pub const MOST_PORTS: usize = 6;

const FIA_BASES: [usize; 3] = [0x16_3000, 0x16_e000, 0x16_f000];
const PIN_ASSIGNMENT: usize = 0x880;
const PHY_READY: usize = 0x890;
const PHY_TAKEN: usize = 0x894;
const LANE_STATE: usize = 0x8a0;
const LANES_ENABLED: usize = 0x8c0;
const PLL_ENABLES: [(usize, usize); 2] = [(0x4_6030, 4), (0x4_6038, 8)];
const CLOCK_GATES: usize = 0x16_4280;
const CLOCK_GATE_FIRST: [u32; 2] = [12, 21];
const MODULAR_FIA: u32 = 1 << 4;
const LIVE_THUNDERBOLT_BIT: u32 = 6;
const LIVE_ALTERNATE_BIT: u32 = 5;
const LANES_MASK: u32 = 0xf;
const PIN_MASK: u32 = 0xf;
const TCSS_STATUS: usize = 0x16_1500;
const TCSS_READY: u32 = 1 << 2;
const TCSS_LIVE_THUNDERBOLT: u32 = 1 << 1;
const TCSS_LIVE_ALTERNATE: u32 = 1;
const DDI_BUF_CTL: usize = 0x64000;
const PORT_STRIDE: usize = 0x100;
const PHY_OWNERSHIP: u32 = 1 << 6;
const PCODE_MAILBOX: usize = 0x13_8124;
const PCODE_DATA_0: usize = 0x13_8128;
const PCODE_DATA_1: usize = 0x13_812c;
const PCODE_READY: u32 = 1 << 31;
const PCODE_ERROR_MASK: u32 = 0xff;
const PCODE_TC_COLD: u32 = 0x26;
const TC_COLD_BLOCK: u32 = 0;
const TC_COLD_EXIT_FAILED: u32 = 1;
const TC_COLD_UNBLOCK: u32 = 1;
const SOUTH_HOTPLUG_LIVE: usize = 0xc_4000;
const SOUTH_TYPE_C_FIRST_BIT: u32 = 24;
const THUNDERBOLT_PLL_ENABLE: usize = 0x4_6020;
const ICE_THUNDERBOLT_PLL_CONFIGURATION: usize = 0x16_4100;
const THUNDERBOLT_PLL_CONFIGURATION: usize = 0x16_429c;
const DCO_FRACTION_SHIFT: u32 = 10;
const ICE_PDIV_5: u32 = 4 << 2;
const ICE_KDIV_1: u32 = 1 << 6;
const ICE_CENTRAL_FREQUENCY_8400: u32 = 3;
const DDI_CLOCK_THUNDERBOLT: [u32; 4] = [0xc << 28, 0xd << 28, 0xe << 28, 0xf << 28];
const AUX_POWER_WELLS: usize = 0x4_5444;
const AUX_POWER_TYPE_C: usize = 3;
const AUX_POWER_THUNDERBOLT: usize = 9;
const COLD: u32 = u32::MAX;
const METEOR_LAKE: u8 = 0x7d;
const PICA_STATUS: usize = 0x16_fe50;
const PICA_ALTERNATE_SHIFT: usize = 16;
const METEOR_BUFFERS: usize = 0x16_f200;
const METEOR_BUFFER_STRIDE: usize = 0x200;
const TCSS_POWER_REQUEST: u32 = 1 << 5;
const TCSS_POWER_STATE: u32 = 1 << 4;
const TIGER_LAKE: u8 = 0x9a;
const ICE_LAKE: u8 = 0x8a;
const ICE_FIRST_PORT: usize = 2;
const ICE_PORTS: usize = 4;
const ICE_CLOCK_GATE_FIRST: u32 = 10;
const ICE_AUX_POWER_TYPE_C: usize = 2;
const ICE_AUX_POWER_THUNDERBOLT: usize = 8;
const ALDER_LAKE_P: [u16; 7] = [0x46a0, 0x46b0, 0x46c0, 0x46d0, 0xa720, 0xa7a0, 0xa7a8];
const ALDER_LAKE_P_SINGLES: [u16; 6] = [0x4626, 0x4628, 0x462a, 0xa721, 0xa7a1, 0xa7a9];

/// How a display engine reaches its Type-C PHYs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavour {
    /// Ice Lake (D788): ports C to F, the MG PHY, ownership through the FIA, no TC-cold.
    Ice,
    /// Tiger Lake: TC-cold through PCODE, ownership through the FIA.
    Tiger,
    /// Alder Lake-P and Raptor Lake-P: readiness in the TCSS, ownership in `DDI_BUF_CTL`.
    Alder,
    /// Meteor and Arrow Lake: liveness in the PICA, TCSS power and ownership in
    /// `PORT_BUF_CTL1`.
    Meteor,
}

/// The flavour of device `device`'s Type-C ports; `None` when it has none.
pub fn flavour(device: u16) -> Option<Flavour> {
    match (device >> 8) as u8 {
        TIGER_LAKE => return Some(Flavour::Tiger),
        ICE_LAKE => return Some(Flavour::Ice),
        METEOR_LAKE => return Some(Flavour::Meteor),
        _ => {}
    }
    let alder = ALDER_LAKE_P
        .iter()
        .any(|&base| device & 0xfff0 == base & 0xfff0)
        || ALDER_LAKE_P_SINGLES.contains(&device);
    alder.then_some(Flavour::Alder)
}

/// What a connected Type-C port carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// DisplayPort over the USB-C connector's lanes, the display owning the PHY.
    DisplayPortAlternate,
    /// DisplayPort tunnelled through Thunderbolt, the PHY Thunderbolt's.
    Thunderbolt,
    /// A legacy connector: a DisplayPort or HDMI socket the board wires straight to the PHY,
    /// which the display owns while something is plugged in.
    Legacy,
}

/// Why a Type-C port could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeCError {
    /// The PHY stayed in TC-cold: its registers read all ones.
    Cold,
    /// No sink is live on the port.
    NotConnected,
    /// The IOM firmware never said the PHY was ready to hand over.
    NotReady,
    /// PCODE did not take or answer the request in time.
    PcodeBusy,
    /// PCODE refused to keep the PHY out of TC-cold.
    PcodeFailed,
    /// The port's AUX power well did not come on.
    NoAuxPower,
}

impl TypeCError {
    pub fn description(self) -> &'static str {
        match self {
            Self::Cold => "the Type-C PHY stayed cold",
            Self::NotConnected => "nothing is connected",
            Self::NotReady => "the Type-C PHY was not handed over",
            Self::PcodeBusy => "PCODE did not answer",
            Self::PcodeFailed => "PCODE kept the Type-C PHY cold",
            Self::NoAuxPower => "the Type-C AUX power did not come on",
        }
    }
}

/// A Type-C port the display now drives: its DDI index, what it carries, its DisplayPort
/// lanes and its pin assignment (0 for none, 1 for A, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Connected {
    pub port: usize,
    pub mode: Mode,
    pub lanes: u8,
    pub pin_assignment: u8,
}

fn wait(
    regs: &(impl RegisterIo + ?Sized),
    place: usize,
    mask: u32,
    wanted: u32,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    loop {
        let value = regs.read32(place);
        if value != COLD && value & mask == wanted {
            return true;
        }
        if !keep_waiting() {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// Asks PCODE to keep Tiger Lake's Type-C PHYs out of TC-cold.
pub fn block_cold(
    regs: &(impl RegisterIo + ?Sized),
    keep_waiting: &mut dyn FnMut() -> bool,
) -> Result<(), TypeCError> {
    if !wait(regs, PCODE_MAILBOX, PCODE_READY, 0, keep_waiting) {
        return Err(TypeCError::PcodeBusy);
    }
    regs.write32(PCODE_DATA_0, TC_COLD_BLOCK);
    regs.write32(PCODE_DATA_1, 0);
    regs.write32(PCODE_MAILBOX, PCODE_READY | PCODE_TC_COLD);
    if !wait(regs, PCODE_MAILBOX, PCODE_READY, 0, keep_waiting) {
        return Err(TypeCError::PcodeBusy);
    }
    if regs.read32(PCODE_MAILBOX) & PCODE_ERROR_MASK != 0
        || regs.read32(PCODE_DATA_0) & TC_COLD_EXIT_FAILED != 0
    {
        return Err(TypeCError::PcodeFailed);
    }
    Ok(())
}

/// Turns on the AUX power well of Type-C port `index` (0 for port D) in `mode`.
pub fn power_aux(
    regs: &(impl RegisterIo + ?Sized),
    index: usize,
    mode: Mode,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> Result<(), TypeCError> {
    let well = index
        + match mode {
            Mode::DisplayPortAlternate | Mode::Legacy => AUX_POWER_TYPE_C,
            Mode::Thunderbolt => AUX_POWER_THUNDERBOLT,
        };
    power_aux_well(regs, well, keep_waiting)
}

/// Turns on Ice Lake's AUX power well for Type-C port `index` (0 for port C) in `mode` (D788):
/// wells 2 to 5 for DisplayPort, 8 to 11 for Thunderbolt.
pub fn power_ice_aux(
    regs: &(impl RegisterIo + ?Sized),
    index: usize,
    mode: Mode,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> Result<(), TypeCError> {
    let well = index
        + match mode {
            Mode::DisplayPortAlternate | Mode::Legacy => ICE_AUX_POWER_TYPE_C,
            Mode::Thunderbolt => ICE_AUX_POWER_THUNDERBOLT,
        };
    power_aux_well(regs, well, keep_waiting)
}

fn power_aux_well(
    regs: &(impl RegisterIo + ?Sized),
    well: usize,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> Result<(), TypeCError> {
    let request = 2 << (2 * well);
    let state = 1 << (2 * well);
    regs.write32(AUX_POWER_WELLS, regs.read32(AUX_POWER_WELLS) | request);
    match wait(regs, AUX_POWER_WELLS, state, state, keep_waiting) {
        true => Ok(()),
        false => Err(TypeCError::NoAuxPower),
    }
}

/// Where Type-C port `index`'s FIA fields are for a `flavour` engine: the FIA's base and the
/// port's slot in it; `None` while the PHY is cold.
pub fn fia_slot(
    regs: &(impl RegisterIo + ?Sized),
    flavour: Flavour,
    index: usize,
) -> Option<(usize, u32)> {
    let first = regs.read32(FIA_BASES[0] + LANE_STATE);
    if first == COLD {
        return None;
    }
    Some(fia(
        flavour == Flavour::Alder || first & MODULAR_FIA != 0,
        index,
    ))
}

/// Tells the FIA that DisplayPort uses `lanes` lanes (1, 2 or 4) on Type-C port `index`
/// (D526): its first ones, or its last ones on a board that reverses the port's lanes.
pub fn set_lane_count(
    regs: &(impl RegisterIo + ?Sized),
    flavour: Flavour,
    index: usize,
    lanes: usize,
    reversed: bool,
) -> Result<(), TypeCError> {
    let (base, slot) = fia_slot(regs, flavour, index).ok_or(TypeCError::Cold)?;
    let field = match (lanes, reversed) {
        (1, false) => 0x1,
        (2, false) => 0x3,
        (1, true) => 0x8,
        (2, true) => 0xc,
        _ => 0xf,
    };
    let shift = 4 * slot;
    let value = regs.read32(base + LANES_ENABLED) & !(0xf << shift) | field << shift;
    regs.write32(base + LANES_ENABLED, value);
    Ok(())
}

/// The DDI index of `flavour`'s first Type-C port: port C on Ice Lake, port D after.
pub fn first_port(flavour: Flavour) -> usize {
    match flavour {
        Flavour::Ice => ICE_FIRST_PORT,
        _ => FIRST_PORT,
    }
}

/// How many Type-C ports `flavour` has at most.
pub fn ports(flavour: Flavour) -> usize {
    match flavour {
        Flavour::Ice => ICE_PORTS,
        _ => MOST_PORTS,
    }
}

/// Ungates Ice Lake's Type-C port `index`'s clock to its DDI (D788).
pub fn ungate_ice_clock(regs: &(impl RegisterIo + ?Sized), index: usize) {
    let bit = ICE_CLOCK_GATE_FIRST + index as u32;
    regs.write32(CLOCK_GATES, regs.read32(CLOCK_GATES) & !(1 << bit));
}

/// The enable register of Type-C port `index`'s PLL (D526).
pub fn pll_enable(flavour: Flavour, index: usize) -> usize {
    let (first, stride) = match flavour {
        Flavour::Ice | Flavour::Tiger => PLL_ENABLES[0],
        Flavour::Alder | Flavour::Meteor => PLL_ENABLES[1],
    };
    first + stride * index
}

/// Ungates Type-C port `index`'s clock to its DDI (D526).
pub fn ungate_clock(regs: &(impl RegisterIo + ?Sized), index: usize) {
    let bit = match index {
        0..=2 => CLOCK_GATE_FIRST[0] + index as u32,
        _ => CLOCK_GATE_FIRST[1] + index as u32 - 3,
    };
    regs.write32(CLOCK_GATES, regs.read32(CLOCK_GATES) & !(1 << bit));
}

fn fia(modular: bool, index: usize) -> (usize, u32) {
    match modular {
        true => (FIA_BASES[(index / 2).min(2)], (index % 2) as u32),
        false => (FIA_BASES[0], index as u32),
    }
}

/// Connects Type-C port `index` (0 for port D) of a `flavour` display engine: keeps its PHY
/// out of TC-cold (Tiger Lake), finds what is live on it, and for DisplayPort alternate mode
/// or a `legacy` connector (the VBT names it neither USB-C nor Thunderbolt; its sink is live
/// in the south display's hot-plug status) waits for the PHY to be handed over and takes it,
/// then reads its lanes and pin assignment (a legacy connector has all four lanes and none).
/// The port's AUX power is the caller's to turn on for the mode.
pub fn connect(
    regs: &(impl RegisterIo + ?Sized),
    flavour: Flavour,
    index: usize,
    legacy: bool,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> Result<Connected, TypeCError> {
    if flavour == Flavour::Tiger {
        block_cold(regs, keep_waiting)?;
    }
    let first = regs.read32(FIA_BASES[0] + LANE_STATE);
    if first == COLD {
        return Err(TypeCError::Cold);
    }
    let modular = match flavour {
        Flavour::Ice => false,
        Flavour::Tiger => first & MODULAR_FIA != 0,
        _ => true,
    };
    let (base, slot) = fia(modular, index);
    let lane_state = regs.read32(base + LANE_STATE);
    let status_place = TCSS_STATUS + 4 * index;
    let mode = match flavour {
        _ if legacy => match legacy_live(regs, index) {
            true => Mode::Legacy,
            false => return Err(TypeCError::NotConnected),
        },
        Flavour::Ice | Flavour::Tiger => {
            let live = |bit: u32| lane_state & 1 << (slot * 8 + bit) != 0;
            match lane_state {
                COLD => return Err(TypeCError::Cold),
                _ if live(LIVE_ALTERNATE_BIT) => Mode::DisplayPortAlternate,
                _ if live(LIVE_THUNDERBOLT_BIT) => Mode::Thunderbolt,
                _ => return Err(TypeCError::NotConnected),
            }
        }
        Flavour::Alder => match regs.read32(status_place) {
            COLD => return Err(TypeCError::Cold),
            status if status & TCSS_LIVE_ALTERNATE != 0 => Mode::DisplayPortAlternate,
            status if status & TCSS_LIVE_THUNDERBOLT != 0 => Mode::Thunderbolt,
            _ => return Err(TypeCError::NotConnected),
        },
        Flavour::Meteor => match regs.read32(PICA_STATUS) {
            status if status & 1 << (PICA_ALTERNATE_SHIFT + index) != 0 => {
                Mode::DisplayPortAlternate
            }
            status if status & 1 << index != 0 => Mode::Thunderbolt,
            _ => return Err(TypeCError::NotConnected),
        },
    };
    let port = first_port(flavour) + index;
    if mode == Mode::Thunderbolt {
        return Ok(Connected {
            port,
            mode,
            lanes: 4,
            pin_assignment: 0,
        });
    }
    let meteor_buffer = METEOR_BUFFERS + index * METEOR_BUFFER_STRIDE;
    if flavour == Flavour::Meteor {
        regs.write32(
            meteor_buffer,
            regs.read32(meteor_buffer) | TCSS_POWER_REQUEST,
        );
    }
    let ready = match flavour {
        Flavour::Ice | Flavour::Tiger => {
            wait(regs, base + PHY_READY, 1 << slot, 1 << slot, keep_waiting)
        }
        Flavour::Alder => wait(regs, status_place, TCSS_READY, TCSS_READY, keep_waiting),
        Flavour::Meteor => {
            wait(regs, status_place, TCSS_READY, TCSS_READY, keep_waiting)
                && wait(
                    regs,
                    meteor_buffer,
                    TCSS_POWER_STATE,
                    TCSS_POWER_STATE,
                    keep_waiting,
                )
        }
    };
    if !ready {
        return Err(TypeCError::NotReady);
    }
    match flavour {
        Flavour::Ice | Flavour::Tiger => {
            let taken = regs.read32(base + PHY_TAKEN);
            regs.write32(base + PHY_TAKEN, taken | 1 << slot);
        }
        Flavour::Alder => {
            let buffer = DDI_BUF_CTL + port * PORT_STRIDE;
            regs.write32(buffer, regs.read32(buffer) | PHY_OWNERSHIP);
        }
        Flavour::Meteor => {
            regs.write32(meteor_buffer, regs.read32(meteor_buffer) | PHY_OWNERSHIP);
        }
    }
    if mode == Mode::Legacy {
        return Ok(Connected {
            port,
            mode,
            lanes: 4,
            pin_assignment: 0,
        });
    }
    let lanes = (regs.read32(base + LANE_STATE) >> (slot * 8) & LANES_MASK).count_ones() as u8;
    let pin_assignment = (regs.read32(base + PIN_ASSIGNMENT) >> (slot * 4) & PIN_MASK) as u8;
    Ok(Connected {
        port,
        mode,
        lanes,
        pin_assignment,
    })
}

/// Asks PCODE to let Tiger Lake's Type-C PHYs back into TC-cold, once the display uses none.
pub fn unblock_cold(
    regs: &(impl RegisterIo + ?Sized),
    keep_waiting: &mut dyn FnMut() -> bool,
) -> Result<(), TypeCError> {
    if !wait(regs, PCODE_MAILBOX, PCODE_READY, 0, keep_waiting) {
        return Err(TypeCError::PcodeBusy);
    }
    regs.write32(PCODE_DATA_0, TC_COLD_UNBLOCK);
    regs.write32(PCODE_DATA_1, 0);
    regs.write32(PCODE_MAILBOX, PCODE_READY | PCODE_TC_COLD);
    match wait(regs, PCODE_MAILBOX, PCODE_READY, 0, keep_waiting) {
        true => Ok(()),
        false => Err(TypeCError::PcodeBusy),
    }
}

/// Whether the south display's hot-plug status says a sink is on legacy Type-C port `index`.
fn legacy_live(regs: &(impl RegisterIo + ?Sized), index: usize) -> bool {
    let live = regs.read32(SOUTH_HOTPLUG_LIVE);
    live != COLD && live & 1 << (SOUTH_TYPE_C_FIRST_BIT + index as u32) != 0
}

const NORTH_HOTPLUG_LIVE: usize = 0x4_4470;
const NORTH_THUNDERBOLT_CONTROL: usize = 0x4_4030;
const NORTH_ALTERNATE_CONTROL: usize = 0x4_4038;
const NORTH_ALTERNATE_FIRST_BIT: u32 = 16;
const HOTPLUG_ENABLE: u32 = 1 << 3;
const HOTPLUG_CAUSES: u32 = 0x3333_3333;

/// Has the display follow what is plugged into Type-C port `index`, for [`plugged`]; Meteor
/// Lake's PICA always does.
pub fn sense_plugs(regs: &(impl RegisterIo + ?Sized), flavour: Flavour, index: usize) {
    if flavour == Flavour::Meteor {
        return;
    }
    for control in [NORTH_THUNDERBOLT_CONTROL, NORTH_ALTERNATE_CONTROL] {
        let value = regs.read32(control) & !HOTPLUG_CAUSES;
        regs.write32(control, value | HOTPLUG_ENABLE << (4 * index));
    }
}

/// Whether a screen is plugged into Type-C port `index`, connected or not: read without waking
/// the port's PHY.
pub fn plugged(regs: &(impl RegisterIo + ?Sized), flavour: Flavour, index: usize) -> bool {
    let north = match flavour {
        Flavour::Meteor => regs.read32(PICA_STATUS),
        _ => regs.read32(NORTH_HOTPLUG_LIVE),
    };
    let screens = 1 << (NORTH_ALTERNATE_FIRST_BIT + index as u32) | 1 << index;
    (north != COLD && north & screens != 0) || legacy_live(regs, index)
}

/// Whether what `connected` found on its port is still plugged in: the FIA's, the TCSS's or
/// the PICA's live state for DisplayPort alternate mode and Thunderbolt, the south display's
/// hot-plug status for a legacy connector.
pub fn still_live(
    regs: &(impl RegisterIo + ?Sized),
    flavour: Flavour,
    connected: &Connected,
) -> bool {
    let index = connected.port - first_port(flavour);
    if connected.mode == Mode::Legacy {
        return legacy_live(regs, index);
    }
    let first = regs.read32(FIA_BASES[0] + LANE_STATE);
    if first == COLD {
        return false;
    }
    let wanted = |alternate: bool, thunderbolt: bool| match connected.mode {
        Mode::DisplayPortAlternate => alternate,
        _ => thunderbolt,
    };
    match flavour {
        Flavour::Ice | Flavour::Tiger => {
            let modular = flavour == Flavour::Tiger && first & MODULAR_FIA != 0;
            let (base, slot) = fia(modular, index);
            let state = regs.read32(base + LANE_STATE);
            let live = |bit: u32| state != COLD && state & 1 << (slot * 8 + bit) != 0;
            wanted(live(LIVE_ALTERNATE_BIT), live(LIVE_THUNDERBOLT_BIT))
        }
        Flavour::Alder => {
            let status = regs.read32(TCSS_STATUS + 4 * index);
            status != COLD
                && wanted(
                    status & TCSS_LIVE_ALTERNATE != 0,
                    status & TCSS_LIVE_THUNDERBOLT != 0,
                )
        }
        Flavour::Meteor => {
            let status = regs.read32(PICA_STATUS);
            wanted(
                status & 1 << (PICA_ALTERNATE_SHIFT + index) != 0,
                status & 1 << index != 0,
            )
        }
    }
}

/// Gives the PHY of the port `connected` names back once the display is done with it (D526):
/// ownership handed back to the IOM through the FIA, `DDI_BUF_CTL` or `PORT_BUF_CTL1`, the
/// TCSS power request dropped on Meteor Lake, and Tiger Lake's PHYs let back into TC-cold. A
/// Thunderbolt port's PHY was never the display's. Tiger Lake's PHYs go back into TC-cold only
/// when `let_cold`: TC-cold is one state for every Type-C port, so the last one given back lets it.
pub fn disconnect(
    regs: &(impl RegisterIo + ?Sized),
    flavour: Flavour,
    connected: &Connected,
    let_cold: bool,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> Result<(), TypeCError> {
    let index = connected.port - first_port(flavour);
    if connected.mode != Mode::Thunderbolt {
        match flavour {
            Flavour::Ice | Flavour::Tiger => {
                let first = regs.read32(FIA_BASES[0] + LANE_STATE);
                let modular = flavour == Flavour::Tiger && first & MODULAR_FIA != 0;
                let (base, slot) = fia(modular, index);
                let taken = regs.read32(base + PHY_TAKEN);
                if taken != COLD {
                    regs.write32(base + PHY_TAKEN, taken & !(1 << slot));
                }
            }
            Flavour::Alder => {
                let buffer = DDI_BUF_CTL + connected.port * PORT_STRIDE;
                regs.write32(buffer, regs.read32(buffer) & !PHY_OWNERSHIP);
            }
            Flavour::Meteor => {
                let buffer = METEOR_BUFFERS + index * METEOR_BUFFER_STRIDE;
                let kept = regs.read32(buffer) & !(PHY_OWNERSHIP | TCSS_POWER_REQUEST);
                regs.write32(buffer, kept);
            }
        }
    }
    match flavour == Flavour::Tiger && let_cold {
        true => unblock_cold(regs, keep_waiting),
        false => Ok(()),
    }
}

/// How one of the MG or Dekel PHY's two lane pairs carries DisplayPort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneMode {
    /// The pair carries none of DisplayPort's lanes: they are USB's under this pin assignment.
    Off,
    /// One DisplayPort lane.
    X1,
    /// Two DisplayPort lanes.
    X2,
}

/// The modes of the MG or Dekel PHY's two lane pairs for a `lanes`-lane DisplayPort link
/// under pin assignment `pin_assignment` (0 for a legacy connector, 1 for A to 6 for F): pin
/// assignments A and B give DisplayPort lanes only at their own widths, and a legacy
/// connector's single lane rides the second pair.
pub fn lane_modes(pin_assignment: u8, lanes: usize) -> [LaneMode; 2] {
    let both = |mode| [mode, mode];
    match (pin_assignment, lanes) {
        (0, 1) => [LaneMode::Off, LaneMode::X1],
        (0, _) => both(LaneMode::X2),
        (1, 4) | (2, 2) => both(LaneMode::X2),
        (1 | 2, _) => both(LaneMode::Off),
        (_, 1) => both(LaneMode::X1),
        _ => both(LaneMode::X2),
    }
}

/// The Thunderbolt PLL's configuration on a `flavour` engine whose reference clock is
/// `reference_khz`: its `CFGCR0` and `CFGCR1`, each at a fixed rate (the PLL is shared by every
/// port tunnelled through Thunderbolt and runs whatever the link rate).
pub fn thunderbolt_pll(flavour: Flavour, reference_khz: u32) -> (u32, u32) {
    let (integer, fraction, dividers) = match (flavour, reference_khz) {
        (Flavour::Ice, 24_000) => (0x151, 0x4000, ICE_PDIV_5 | ICE_KDIV_1),
        (Flavour::Ice, _) => (0x1a5, 0x7000, ICE_PDIV_5 | ICE_KDIV_1),
        (_, 24_000) => (0x43, 0x4000, 0),
        _ => (0x54, 0x3000, 0),
    };
    let central = match flavour {
        Flavour::Ice => ICE_CENTRAL_FREQUENCY_8400,
        _ => 0,
    };
    (integer | fraction << DCO_FRACTION_SHIFT, dividers | central)
}

/// The Thunderbolt PLL's enable register and the place of its `CFGCR0` (`CFGCR1` follows).
pub fn thunderbolt_pll_registers(flavour: Flavour) -> (usize, usize) {
    match flavour {
        Flavour::Ice => (THUNDERBOLT_PLL_ENABLE, ICE_THUNDERBOLT_PLL_CONFIGURATION),
        _ => (THUNDERBOLT_PLL_ENABLE, THUNDERBOLT_PLL_CONFIGURATION),
    }
}

/// The `DDI_CLK_SEL` value clocking a port from the Thunderbolt PLL at port clock `link_khz`
/// (162,000 to 810,000).
pub fn thunderbolt_clock_select(link_khz: u32) -> Option<u32> {
    let index = match link_khz {
        162_000 => 0,
        270_000 => 1,
        540_000 => 2,
        810_000 => 3,
        _ => return None,
    };
    Some(DDI_CLOCK_THUNDERBOLT[index])
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::BTreeMap;
    use core::cell::RefCell;

    #[derive(Default)]
    struct Registers(RefCell<BTreeMap<usize, u32>>);

    impl Registers {
        fn set(&self, at: usize, value: u32) {
            self.0.borrow_mut().insert(at, value);
        }
    }

    impl RegisterIo for Registers {
        fn read8(&self, offset: usize) -> u8 {
            self.read32(offset) as u8
        }
        fn write8(&self, offset: usize, value: u8) {
            self.set(offset, value.into());
        }
        fn read16(&self, offset: usize) -> u16 {
            self.read32(offset) as u16
        }
        fn write16(&self, offset: usize, value: u16) {
            self.set(offset, value.into());
        }
        fn read32(&self, offset: usize) -> u32 {
            self.0.borrow().get(&offset).copied().unwrap_or(0)
        }
        fn write32(&self, offset: usize, value: u32) {
            self.set(offset, value);
        }
    }

    #[test]
    fn devices_name_their_type_c_flavour() {
        assert_eq!(flavour(0x9a49), Some(Flavour::Tiger));
        assert_eq!(flavour(0x46a6), Some(Flavour::Alder));
        assert_eq!(flavour(0xa7a1), Some(Flavour::Alder));
        assert_eq!(flavour(0x7d55), Some(Flavour::Meteor));
        assert_eq!(flavour(0x4680), None);
    }

    #[test]
    fn a_tiger_lake_port_in_alternate_mode_is_taken_with_its_lanes() {
        let regs = Registers::default();
        let modular_fia2 = FIA_BASES[1];
        regs.set(FIA_BASES[0] + LANE_STATE, MODULAR_FIA);
        regs.set(
            modular_fia2 + LANE_STATE,
            (1 << (8 + LIVE_ALTERNATE_BIT)) | 0x3 << 8,
        );
        regs.set(modular_fia2 + PHY_READY, 1 << 1);
        regs.set(modular_fia2 + PIN_ASSIGNMENT, 4 << 4);
        let mut requests = alloc::vec::Vec::new();
        let connected = connect(&regs, Flavour::Tiger, 3, false, &mut || {
            let mailbox = regs.read32(PCODE_MAILBOX);
            if mailbox & PCODE_READY != 0 {
                requests.push(mailbox);
                regs.set(PCODE_MAILBOX, 0);
            }
            true
        })
        .unwrap();
        assert_eq!(
            connected,
            Connected {
                port: 6,
                mode: Mode::DisplayPortAlternate,
                lanes: 2,
                pin_assignment: 4,
            }
        );
        assert_eq!(regs.read32(modular_fia2 + PHY_TAKEN), 1 << 1);
        assert_eq!(requests, alloc::vec![PCODE_READY | PCODE_TC_COLD]);
    }

    #[test]
    fn an_alder_lake_port_takes_ownership_in_its_buffer_control() {
        let regs = Registers::default();
        regs.set(FIA_BASES[0] + LANE_STATE, 0xf);
        regs.set(TCSS_STATUS, TCSS_LIVE_ALTERNATE | TCSS_READY);
        regs.set(FIA_BASES[0] + PIN_ASSIGNMENT, 3);
        let connected = connect(&regs, Flavour::Alder, 0, false, &mut || true).unwrap();
        assert_eq!(connected.lanes, 4);
        assert_eq!(
            regs.read32(DDI_BUF_CTL + 3 * PORT_STRIDE) & PHY_OWNERSHIP,
            PHY_OWNERSHIP
        );
        regs.set(TCSS_STATUS + 4, 0);
        let unplugged = connect(&regs, Flavour::Alder, 1, false, &mut || true);
        assert_eq!(unplugged, Err(TypeCError::NotConnected));
        regs.set(FIA_BASES[0] + LANE_STATE, COLD);
        assert_eq!(
            connect(&regs, Flavour::Alder, 0, false, &mut || true),
            Err(TypeCError::Cold)
        );
    }

    #[test]
    fn a_legacy_connector_is_live_in_the_south_display_and_takes_four_lanes() {
        let regs = Registers::default();
        regs.set(FIA_BASES[0] + LANE_STATE, 0);
        regs.set(TCSS_STATUS + 4, TCSS_READY);
        assert_eq!(
            connect(&regs, Flavour::Alder, 1, true, &mut || true),
            Err(TypeCError::NotConnected)
        );
        regs.set(SOUTH_HOTPLUG_LIVE, 1 << (SOUTH_TYPE_C_FIRST_BIT + 1));
        let connected = connect(&regs, Flavour::Alder, 1, true, &mut || true).unwrap();
        assert_eq!(
            connected,
            Connected {
                port: 4,
                mode: Mode::Legacy,
                lanes: 4,
                pin_assignment: 0,
            }
        );
        assert!(still_live(&regs, Flavour::Alder, &connected));
        regs.set(SOUTH_HOTPLUG_LIVE, 0);
        assert!(!still_live(&regs, Flavour::Alder, &connected));
        let buffer = DDI_BUF_CTL + 4 * PORT_STRIDE;
        assert_eq!(regs.read32(buffer) & PHY_OWNERSHIP, PHY_OWNERSHIP);
        disconnect(&regs, Flavour::Alder, &connected, true, &mut || true).unwrap();
        assert_eq!(regs.read32(buffer) & PHY_OWNERSHIP, 0);
    }

    #[test]
    fn a_tiger_lake_phy_goes_back_to_the_fia_and_into_tc_cold() {
        let regs = Registers::default();
        regs.set(FIA_BASES[0] + LANE_STATE, 1 << LIVE_ALTERNATE_BIT | 0xf);
        regs.set(FIA_BASES[0] + PHY_TAKEN, 0x3);
        let connected = Connected {
            port: 3,
            mode: Mode::DisplayPortAlternate,
            lanes: 4,
            pin_assignment: 3,
        };
        assert!(still_live(&regs, Flavour::Tiger, &connected));
        let mut requests = alloc::vec::Vec::new();
        disconnect(&regs, Flavour::Tiger, &connected, true, &mut || {
            let mailbox = regs.read32(PCODE_MAILBOX);
            if mailbox & PCODE_READY != 0 {
                requests.push(regs.read32(PCODE_DATA_0));
                regs.set(PCODE_MAILBOX, 0);
            }
            true
        })
        .unwrap();
        assert_eq!(regs.read32(FIA_BASES[0] + PHY_TAKEN), 0x2);
        assert_eq!(requests, alloc::vec![TC_COLD_UNBLOCK]);
    }

    #[test]
    fn lane_pairs_follow_the_pin_assignment_and_width() {
        use LaneMode::{Off, X1, X2};
        assert_eq!(lane_modes(0, 1), [Off, X1]);
        assert_eq!(lane_modes(0, 4), [X2, X2]);
        assert_eq!(lane_modes(1, 4), [X2, X2]);
        assert_eq!(lane_modes(1, 2), [Off, Off]);
        assert_eq!(lane_modes(2, 2), [X2, X2]);
        assert_eq!(lane_modes(3, 1), [X1, X1]);
        assert_eq!(lane_modes(4, 2), [X2, X2]);
        assert_eq!(lane_modes(6, 1), [X1, X1]);
    }

    #[test]
    fn the_thunderbolt_pll_runs_fixed_and_ports_pick_their_rate_from_it() {
        assert_eq!(
            thunderbolt_pll(Flavour::Tiger, 38_400),
            (0x54 | 0x3000 << 10, 0)
        );
        assert_eq!(
            thunderbolt_pll(Flavour::Ice, 24_000),
            (0x151 | 0x4000 << 10, ICE_PDIV_5 | ICE_KDIV_1 | 3)
        );
        assert_eq!(thunderbolt_clock_select(540_000), Some(0xe << 28));
        assert_eq!(thunderbolt_clock_select(1_000_000), None);
        assert_eq!(
            thunderbolt_pll_registers(Flavour::Alder),
            (0x4_6020, 0x16_429c)
        );
    }
}
