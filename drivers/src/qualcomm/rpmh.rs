//! RPMh (#230), the resource power manager every Snapdragon since the SDM845 shares between
//! its processors: the command database the boot firmware leaves in memory, which names each
//! shared resource's address (`lcx.lvl`, `lmx.lvl`, ...) and the levels it takes, and the
//! application processor's resource state coordinator (RSC), whose trigger command sets (TCS)
//! carry votes to it. A vote is written into a TCS kept for active-only requests, triggered,
//! and waited for until the TCS reports it done.

use crate::io::RegisterIo;

const DATABASE_MAGIC: [u8; 4] = [0xdb, 0x30, 0x03, 0x0c];
const DATABASE_MAGIC_AT: usize = 4;
const SLAVES: usize = 8;
const SLAVE_HEADERS_AT: usize = 8;
const SLAVE_HEADER_BYTES: usize = 16;
const DATABASE_DATA_AT: usize = SLAVE_HEADERS_AT + SLAVES * SLAVE_HEADER_BYTES + 8;
const ENTRY_BYTES: usize = 24;
const ENTRY_NAME_BYTES: usize = 8;
const LEVEL_BYTES: usize = 2;

/// The command database, through the memory it sits in.
pub struct CommandDatabase<R: RegisterIo> {
    pub memory: R,
}

/// A resource the database names: its address on the RPMh bus and the extra data (for a
/// power rail, the voltage level of each of its corners).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resource {
    pub address: u32,
    pub extra_at: usize,
    pub extra_bytes: usize,
}

impl Resource {
    /// How many corners a power rail resource has: one per two bytes of extra data.
    pub fn corners(&self) -> usize {
        self.extra_bytes / LEVEL_BYTES
    }
}

impl<R: RegisterIo> CommandDatabase<R> {
    /// Whether the memory holds a command database.
    pub fn is_valid(&self) -> bool {
        (0..4).all(|index| self.memory.read8(DATABASE_MAGIC_AT + index) == DATABASE_MAGIC[index])
    }

    fn name_matches(&self, entry: usize, name: &[u8]) -> bool {
        (0..ENTRY_NAME_BYTES).all(|index| {
            let wanted = name.get(index).copied().unwrap_or(0);
            self.memory.read8(entry + index) == wanted
        })
    }

    /// The resource named `name` (at most eight bytes, such as `b"lcx.lvl"`).
    pub fn resource(&self, name: &[u8]) -> Option<Resource> {
        if !self.is_valid() || name.len() > ENTRY_NAME_BYTES {
            return None;
        }
        for slave in 0..SLAVES {
            let header = SLAVE_HEADERS_AT + slave * SLAVE_HEADER_BYTES;
            if self.memory.read16(header) == 0 {
                break;
            }
            let entries = DATABASE_DATA_AT + usize::from(self.memory.read16(header + 2));
            let extra = DATABASE_DATA_AT + usize::from(self.memory.read16(header + 4));
            let count = usize::from(self.memory.read16(header + 6));
            for index in 0..count {
                let entry = entries + index * ENTRY_BYTES;
                if self.name_matches(entry, name) {
                    return Some(Resource {
                        address: self.memory.read32(entry + 16),
                        extra_at: extra + usize::from(self.memory.read16(entry + 22)),
                        extra_bytes: usize::from(self.memory.read16(entry + 20)),
                    });
                }
            }
        }
        None
    }
}

/// The kinds of trigger command sets, as the device tree's `qcom,tcs-config` names them.
pub mod kind {
    pub const SLEEP: u32 = 0;
    pub const WAKE: u32 = 1;
    pub const ACTIVE: u32 = 2;
    pub const CONTROL: u32 = 3;
}

const KINDS: usize = 4;
const VERSION_AT: usize = 0;
const MAJOR_SHIFT: u32 = 16;
const PARENT_CHILD_CONFIG: usize = 0x0c;
const TCS_COUNT_BITS: u32 = 6;
const TCS_COUNT_MASK: u32 = 0x3f;
const TCS_STRIDE: usize = 672;
const IRQ_ENABLE: usize = 0x00;
const IRQ_STATUS: usize = 0x04;
const IRQ_CLEAR: usize = 0x08;
const AMC_ENABLE: u32 = 1 << 16;
const AMC_TRIGGER: u32 = 1 << 24;
const MESSAGE_LENGTH: u32 = 8;
const RESPONSE_REQUIRED: u32 = 1 << 8;
const WRITE: u32 = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TcsRegisters {
    control: usize,
    status: usize,
    command_enable: usize,
    message_id: usize,
    address: usize,
    data: usize,
}

const VERSION_2: TcsRegisters = TcsRegisters {
    control: 0x14,
    status: 0x18,
    command_enable: 0x1c,
    message_id: 0x30,
    address: 0x34,
    data: 0x38,
};

const VERSION_3: TcsRegisters = TcsRegisters {
    control: 0x24,
    status: 0x28,
    command_enable: 0x2c,
    message_id: 0x34,
    address: 0x38,
    data: 0x3c,
};

/// The application processor's RSC: its DRV register block (`drv-<id>`), where its TCSs start
/// in it (`qcom,tcs-offset`) and the TCS that carries active votes.
pub struct Rsc<R: RegisterIo> {
    regs: R,
    tcs_offset: usize,
    layout: TcsRegisters,
    tcs: usize,
}

impl<R: RegisterIo> Rsc<R> {
    /// The RSC whose DRV `drv` registers are `regs`, its TCSs at `tcs_offset` and grouped as
    /// `config` says (`qcom,tcs-config`: four pairs of a kind and a count, in hardware order):
    /// `None` when no TCS can carry an active vote.
    pub fn new(regs: R, tcs_offset: usize, drv: u32, config: [(u32, u32); KINDS]) -> Option<Self> {
        let layout = match (regs.read32(VERSION_AT) >> MAJOR_SHIFT) & 0xff {
            0..=2 => VERSION_2,
            _ => VERSION_3,
        };
        let most = (regs.read32(PARENT_CHILD_CONFIG) >> (TCS_COUNT_BITS * drv)) & TCS_COUNT_MASK;
        let mut first = [None; KINDS];
        let mut next = 0u32;
        for (kind, count) in config {
            if count == 0 || kind == kind::CONTROL || kind as usize >= KINDS {
                continue;
            }
            first[kind as usize] = Some(next);
            next += count;
        }
        if next > most {
            return None;
        }
        let tcs = first[kind::ACTIVE as usize].or(first[kind::WAKE as usize])? as usize;
        Some(Self {
            regs,
            tcs_offset,
            layout,
            tcs,
        })
    }

    fn register(&self, register: usize) -> usize {
        self.tcs_offset + TCS_STRIDE * self.tcs + register
    }

    fn set_control(&self, value: u32) {
        self.regs.write32(self.register(self.layout.control), value);
    }

    /// Votes `data` for the resource at `address` while the processor is active, and waits
    /// until RPMh acknowledged it: whether it did before `keep_waiting` gave up.
    pub fn write_active(
        &self,
        address: u32,
        data: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let bit = 1u32 << self.tcs;
        loop {
            if self.regs.read32(self.register(self.layout.status)) != 0 {
                break;
            }
            if !keep_waiting() {
                return false;
            }
        }
        let enable = self.regs.read32(self.tcs_offset + IRQ_ENABLE);
        self.regs
            .write32(self.tcs_offset + IRQ_ENABLE, enable | bit);
        self.set_control(0);
        self.regs.write32(
            self.register(self.layout.message_id),
            MESSAGE_LENGTH | RESPONSE_REQUIRED | WRITE,
        );
        self.regs
            .write32(self.register(self.layout.address), address);
        self.regs.write32(self.register(self.layout.data), data);
        self.regs
            .write32(self.register(self.layout.command_enable), 1);
        self.set_control(AMC_ENABLE);
        self.set_control(AMC_ENABLE | AMC_TRIGGER);
        let done = loop {
            if self.regs.read32(self.tcs_offset + IRQ_STATUS) & bit != 0 {
                break true;
            }
            if !keep_waiting() {
                break false;
            }
        };
        self.set_control(0);
        self.regs
            .write32(self.register(self.layout.command_enable), 0);
        self.regs.write32(self.tcs_offset + IRQ_CLEAR, bit);
        done
    }
}

const REGULATOR_VOLTAGE: u32 = 0x0;
const REGULATOR_ENABLE: u32 = 0x4;

/// The RPMh resource of a PMIC regulator: its node's name in the device tree's
/// `qcom,*-rpmh-regulators` (`ldo14`, `smps5`, `bob`, `vs1`) and that node's `qcom,pmic-id`
/// (`b`), as the command database names it (`ldob14`, `smpb5`, `bobb1`, `vsb1`).
pub fn regulator_resource(node_name: &[u8], pmic_id: &[u8]) -> Option<alloc::vec::Vec<u8>> {
    let name = node_name.split(|&byte| byte == b'@').next()?;
    let (kind, number): (&[u8], &[u8]) = if let Some(number) = name.strip_prefix(b"ldo") {
        (b"ldo", number)
    } else if let Some(number) = name.strip_prefix(b"smps") {
        (b"smp", number)
    } else if let Some(number) = name.strip_prefix(b"vs") {
        (b"vs", number)
    } else if name.starts_with(b"bob") {
        (b"bob", b"1")
    } else {
        return None;
    };
    let id = pmic_id.split(|&byte| byte == 0).next()?;
    if id.is_empty() || number.is_empty() || !number.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut resource = alloc::vec::Vec::with_capacity(8);
    resource.extend_from_slice(kind);
    resource.extend_from_slice(id);
    resource.extend_from_slice(number);
    Some(resource)
}

/// Switches the PMIC regulator RPMh calls `name` on at `millivolts` while the processor is
/// active: whether RPMh took both votes.
pub fn enable_regulator<D: RegisterIo, R: RegisterIo>(
    database: &CommandDatabase<D>,
    rsc: &Rsc<R>,
    name: &[u8],
    millivolts: u32,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    let Some(resource) = database.resource(name) else {
        return false;
    };
    let address = resource.address;
    (millivolts == 0 || rsc.write_active(address + REGULATOR_VOLTAGE, millivolts, keep_waiting))
        && rsc.write_active(address + REGULATOR_ENABLE, 1, keep_waiting)
}

/// Votes the highest corner of power rail `name` (such as `b"lcx.lvl"`) through `rsc`, as a
/// coprocessor needs before it starts: whether RPMh took the vote.
pub fn vote_highest_corner<D: RegisterIo, R: RegisterIo>(
    database: &CommandDatabase<D>,
    rsc: &Rsc<R>,
    name: &[u8],
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    let Some(resource) = database.resource(name) else {
        return false;
    };
    let Some(highest) = resource.corners().checked_sub(1) else {
        return false;
    };
    rsc.write_active(resource.address, highest as u32, keep_waiting)
}

/// Votes power rail `name` down to its lowest corner again, as once a coprocessor took over
/// its own votes (#235): whether RPMh took the vote.
pub fn vote_lowest_corner<D: RegisterIo, R: RegisterIo>(
    database: &CommandDatabase<D>,
    rsc: &Rsc<R>,
    name: &[u8],
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    let Some(resource) = database.resource(name) else {
        return false;
    };
    rsc.write_active(resource.address, 0, keep_waiting)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::cell::RefCell;

    struct Memory(RefCell<Vec<u8>>);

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

    #[test]
    fn the_database_names_a_rails_address_and_corners() {
        let memory = Memory(RefCell::new(vec![0u8; 0x400]));
        let database = CommandDatabase { memory: &memory };
        database
            .memory
            .write32(4, u32::from_le_bytes(DATABASE_MAGIC));
        database.memory.write16(SLAVE_HEADERS_AT, 3);
        database.memory.write16(SLAVE_HEADERS_AT + 2, 0);
        database.memory.write16(SLAVE_HEADERS_AT + 4, 0x100);
        database.memory.write16(SLAVE_HEADERS_AT + 6, 2);
        let second = DATABASE_DATA_AT + ENTRY_BYTES;
        for (index, &byte) in b"lcx.lvl".iter().enumerate() {
            database.memory.write8(second + index, byte);
        }
        database.memory.write32(second + 16, 0x3_0010);
        database.memory.write16(second + 20, 32);
        database.memory.write16(second + 22, 0x40);
        let rail = database.resource(b"lcx.lvl").unwrap();
        assert_eq!(rail.address, 0x3_0010);
        assert_eq!(rail.corners(), 16);
        assert_eq!(rail.extra_at, DATABASE_DATA_AT + 0x140);
        assert_eq!(database.resource(b"lmx.lvl"), None);
    }

    #[test]
    fn an_active_vote_goes_through_the_active_tcs_after_the_sleep_and_wake_ones() {
        let regs = FakeRegs::default();
        regs.script_reads(VERSION_AT, &[3 << 16]);
        regs.script_reads(PARENT_CHILD_CONFIG, &[10 << 12]);
        let config = [
            (kind::ACTIVE, 2),
            (kind::SLEEP, 3),
            (kind::WAKE, 3),
            (kind::CONTROL, 1),
        ];
        let rsc = Rsc::new(regs, 0xd00, 2, config).unwrap();
        assert_eq!(rsc.tcs, 0);
        let config = [
            (kind::SLEEP, 3),
            (kind::WAKE, 3),
            (kind::ACTIVE, 2),
            (kind::CONTROL, 0),
        ];
        let regs = FakeRegs::default();
        regs.script_reads(VERSION_AT, &[3 << 16]);
        regs.script_reads(PARENT_CHILD_CONFIG, &[10 << 12]);
        let rsc = Rsc::new(regs, 0xd00, 2, config).unwrap();
        assert_eq!(rsc.tcs, 6);
        let tcs = 0xd00 + TCS_STRIDE * 6;
        rsc.regs.script_reads(tcs + VERSION_3.status, &[1]);
        rsc.regs.script_reads(0xd00 + IRQ_STATUS, &[0, 1 << 6]);
        assert!(rsc.write_active(0x3_0010, 15, &mut || true));
        let writes = rsc.regs.writes();
        assert!(writes.contains(&(tcs + VERSION_3.address, 0x3_0010)));
        assert!(writes.contains(&(tcs + VERSION_3.data, 15)));
        assert!(writes.contains(&(tcs + VERSION_3.control, AMC_ENABLE | AMC_TRIGGER)));
        assert!(writes.contains(&(0xd00 + IRQ_CLEAR, 1 << 6)));
    }
}
