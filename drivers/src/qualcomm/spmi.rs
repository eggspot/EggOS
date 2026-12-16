//! Qualcomm's SPMI PMIC arbiter (#232), versions 5 and 7, through which the application
//! processor reaches its PMICs' peripherals (the WLED backlight among them). A peripheral is
//! named by its PMIC's slave id and the high byte of its address (its PPID); the arbiter's
//! table maps PPIDs to channels (APIDs), each owned by one execution environment. A write goes
//! through the channel's own registers, a read through this environment's observer channel:
//! the command word, the data words, then the status word until it says done.
//!
//! Versions 1 to 3 (MSM8974, MSM8916, MSM8996; #234) work the same way with other places:
//! version 1 has no table and talks through one fixed channel in its core block, its command
//! naming the slave; versions 2 and 3 list PPIDs from 0x800 of the core block and place each
//! channel at 0x8000 per channel and 0x1000 per execution environment in both the channel and
//! the observer blocks.

use crate::io::RegisterIo;

const VERSION: usize = 0x0000;
const FEATURES: usize = 0x0004;
const PERIPHERAL_MASK: u32 = 0x7ff;
const VERSION_2: u32 = 0x2001_0000;
const VERSION_5: u32 = 0x5000_0000;
const VERSION_7: u32 = 0x7000_0000;
const VERSION_8: u32 = 0x8000_0000;
const COMMAND: usize = 0x00;
const STATUS: usize = 0x08;
const WRITE_DATA: [usize; 2] = [0x10, 0x14];
const READ_DATA: [usize; 2] = [0x18, 0x1c];
const DONE: u32 = 1 << 0;
const FAILED: u32 = 1 << 1;
const DENIED: u32 = 1 << 2;
const EXTENDED_WRITE_LONG: u32 = 0;
const EXTENDED_READ_LONG: u32 = 1;
const OPCODE_SHIFT: u32 = 27;
const OWNER_MASK: u32 = 0x7;
const PPID_SHIFT: u32 = 8;
const PPID_MASK: u32 = 0xfff;
const MOST_BYTES: usize = 8;
const VERSION_2_CHANNELS: usize = 512;
const SLAVE_SHIFT: u32 = 20;

/// The arbiter's generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    One,
    Two,
    Five,
    Seven,
}

impl Generation {
    fn map(self, apid: usize) -> usize {
        match self {
            Self::One | Self::Two => 0x800 + 4 * apid,
            Self::Five => 0x900 + 4 * apid,
            Self::Seven => 0x2000 + 4 * apid,
        }
    }

    fn owner(self, apid: usize) -> usize {
        match self {
            Self::One | Self::Two | Self::Five => 0x700 + 4 * apid,
            Self::Seven => 4 * apid,
        }
    }

    fn observer(self, environment: usize, apid: usize) -> usize {
        match self {
            Self::One => 0x800 + 0x80 * environment,
            Self::Two => 0x1000 * environment + 0x8000 * apid,
            Self::Five => 0x10000 * environment + 0x80 * apid,
            Self::Seven => 0x8000 * environment + 0x20 * apid,
        }
    }

    fn channel(self, environment: usize, apid: usize) -> usize {
        match self {
            Self::One => 0x800 + 0x80 * environment,
            Self::Two => 0x1000 * environment + 0x8000 * apid,
            Self::Five => 0x10000 * apid,
            Self::Seven => 0x1000 * apid,
        }
    }
}

/// Why a transfer failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpmiError {
    /// No channel serves the peripheral.
    NoChannel,
    /// The channel belongs to another execution environment.
    NotOurs,
    /// More than eight bytes, or none.
    Length,
    /// The PMIC did not answer, or refused.
    Failed,
    /// The arbiter did not finish before the deadline.
    TimedOut,
}

/// The arbiter: its core, channel, observer and configuration register blocks (`core`,
/// `chnls`, `obsrvr`, `cnfg`) and this processor's execution environment (`qcom,ee`).
pub struct PmicArbiter<R: RegisterIo> {
    pub core: R,
    pub channels: R,
    pub observer: R,
    pub config: R,
    pub environment: usize,
    generation: Generation,
}

impl<R: RegisterIo> PmicArbiter<R> {
    /// The arbiter over these blocks, `None` for a version past 7. Version 1 has neither a
    /// channel nor an observer block: pass its core block for both, and its channel
    /// (`qcom,channel`) as `environment`.
    pub fn new(core: R, channels: R, observer: R, config: R, environment: usize) -> Option<Self> {
        let generation = match core.read32(VERSION) {
            version if version < VERSION_2 => Generation::One,
            version if version < VERSION_5 => Generation::Two,
            version if version < VERSION_7 => Generation::Five,
            version if version < VERSION_8 => Generation::Seven,
            _ => return None,
        };
        Some(Self {
            core,
            channels,
            observer,
            config,
            environment,
            generation,
        })
    }

    fn channel_of(&self, ppid: u32) -> Result<(usize, bool), SpmiError> {
        let count = match self.generation {
            Generation::One => return Ok((0, true)),
            Generation::Two => VERSION_2_CHANNELS,
            _ => (self.core.read32(FEATURES) & PERIPHERAL_MASK) as usize,
        };
        let mut found = None;
        for apid in 0..count {
            let entry = self.core.read32(self.generation.map(apid));
            if entry == 0 || (entry >> PPID_SHIFT) & PPID_MASK != ppid {
                continue;
            }
            let owner = (self.config.read32(self.generation.owner(apid)) & OWNER_MASK) as usize;
            let ours = owner == self.environment;
            if found.is_none() || ours {
                found = Some((apid, ours));
            }
        }
        found.ok_or(SpmiError::NoChannel)
    }

    fn command(&self, opcode: u32, slave: u8, address: u16, length: usize) -> u32 {
        let common = (opcode << OPCODE_SHIFT) | ((length as u32 - 1) & 0x7);
        match self.generation {
            Generation::One => {
                common | u32::from(slave & 0xf) << SLAVE_SHIFT | u32::from(address) << 4
            }
            _ => common | u32::from(address & 0xff) << 4,
        }
    }

    fn wait(
        registers: &R,
        status: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), SpmiError> {
        loop {
            let value = registers.read32(status);
            if value & DONE != 0 {
                return match value & (FAILED | DENIED) {
                    0 => Ok(()),
                    _ => Err(SpmiError::Failed),
                };
            }
            if !keep_waiting() {
                return Err(SpmiError::TimedOut);
            }
        }
    }

    /// Writes `bytes` (one to eight) at `address` of PMIC slave `slave`.
    pub fn write(
        &self,
        slave: u8,
        address: u16,
        bytes: &[u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), SpmiError> {
        if bytes.is_empty() || bytes.len() > MOST_BYTES {
            return Err(SpmiError::Length);
        }
        let ppid = (u32::from(slave) << 8) | u32::from(address >> 8);
        let (apid, ours) = self.channel_of(ppid)?;
        if !ours {
            return Err(SpmiError::NotOurs);
        }
        let base = self.generation.channel(self.environment, apid);
        for (word, chunk) in bytes.chunks(4).enumerate() {
            let mut data = [0u8; 4];
            data[..chunk.len()].copy_from_slice(chunk);
            self.channels
                .write32(base + WRITE_DATA[word], u32::from_le_bytes(data));
        }
        let command = self.command(EXTENDED_WRITE_LONG, slave, address, bytes.len());
        self.channels.write32(base + COMMAND, command);
        Self::wait(&self.channels, base + STATUS, keep_waiting)
    }

    /// Reads `out.len()` bytes (one to eight) at `address` of PMIC slave `slave`.
    pub fn read(
        &self,
        slave: u8,
        address: u16,
        out: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), SpmiError> {
        if out.is_empty() || out.len() > MOST_BYTES {
            return Err(SpmiError::Length);
        }
        let ppid = (u32::from(slave) << 8) | u32::from(address >> 8);
        let (apid, _) = self.channel_of(ppid)?;
        let base = self.generation.observer(self.environment, apid);
        let command = self.command(EXTENDED_READ_LONG, slave, address, out.len());
        self.observer.write32(base + COMMAND, command);
        Self::wait(&self.observer, base + STATUS, keep_waiting)?;
        for (word, chunk) in out.chunks_mut(4).enumerate() {
            let data = self.observer.read32(base + READ_DATA[word]).to_le_bytes();
            chunk.copy_from_slice(&data[..chunk.len()]);
        }
        Ok(())
    }

    /// Sets the bits of `mask` in the byte at `address` of slave `slave` to those of `value`.
    pub fn update(
        &self,
        slave: u8,
        address: u16,
        (mask, value): (u8, u8),
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), SpmiError> {
        let mut byte = [0u8];
        self.read(slave, address, &mut byte, keep_waiting)?;
        let updated = (byte[0] & !mask) | (value & mask);
        self.write(slave, address, &[updated], keep_waiting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_write_goes_through_our_channel_and_waits_for_done() {
        let core = FakeRegs::default();
        core.script_reads(VERSION, &[0x5001_0000]);
        core.script_reads(FEATURES, &[4]);
        core.script_reads(0x900 + 8, &[(3 << 8 | 0xd8) << 8]);
        let config = FakeRegs::default();
        config.script_reads(0x700 + 8, &[1]);
        let channels = FakeRegs::default();
        channels.script_reads(0x20000 + STATUS, &[0, DONE]);
        let arbiter = PmicArbiter::new(core, channels, FakeRegs::default(), config, 1).unwrap();
        arbiter.write(3, 0xd846, &[0x80], &mut || true).unwrap();
        let writes = arbiter.channels.writes();
        assert!(writes.contains(&(0x20000 + WRITE_DATA[0], 0x80)));
        assert!(writes.contains(&(0x20000 + COMMAND, 0x46 << 4)));
        assert_eq!(
            arbiter.write(3, 0xd900, &[1], &mut || true),
            Err(SpmiError::NoChannel)
        );
    }

    #[test]
    fn version_2_finds_its_channel_from_the_core_table_and_version_1_names_the_slave() {
        let core = FakeRegs::default();
        core.script_reads(VERSION, &[0x2001_0000]);
        core.script_reads(0x800 + 4 * 6, &[(3 << 8 | 0xd8) << 8]);
        let config = FakeRegs::default();
        config.script_reads(0x700 + 4 * 6, &[0]);
        let channels = FakeRegs::default();
        channels.script_reads(0x8000 * 6 + STATUS, &[DONE]);
        let arbiter = PmicArbiter::new(core, channels, FakeRegs::default(), config, 0).unwrap();
        arbiter.write(3, 0xd846, &[0x80], &mut || true).unwrap();
        assert!(
            arbiter
                .channels
                .writes()
                .contains(&(0x8000 * 6 + COMMAND, 0x46 << 4))
        );
        let core = FakeRegs::default();
        core.script_reads(VERSION, &[0x1000_0000]);
        core.script_reads(0x800 + STATUS, &[DONE]);
        let first = PmicArbiter::new(
            core,
            FakeRegs::default(),
            FakeRegs::default(),
            FakeRegs::default(),
            0,
        )
        .unwrap();
        assert_eq!(
            first.command(EXTENDED_WRITE_LONG, 1, 0xd846, 1),
            1 << 20 | 0xd846 << 4
        );
    }
}
