//! Qualcomm's QUP I2C controller (#224), polled in FIFO mode with its first tag set: enough for
//! a bridge's registers. A write queues a start tag with the target's address, then data tags,
//! the last one a stop tag, two 16-bit tags to a FIFO word; a read queues a start tag and a
//! receive tag with the length, then takes the bytes from the input FIFO, two to a word. The
//! controller runs between its reset and run states, and a refused byte shows as `NACK` in its
//! I2C status.

use super::{I2cBus, I2cError};
use crate::io::RegisterIo;

/// The device tree `compatible` strings of the controllers.
pub const COMPATIBLE: [&[u8]; 2] = [b"qcom,i2c-qup-v2.1.1", b"qcom,i2c-qup-v2.2.1"];

const CONFIG: usize = 0x000;
const MINI_CORE_I2C: u32 = 2 << 8;
const TAG_WORD_BITS: u32 = 15;
const NO_INPUT: u32 = 1 << 7;
const STATE: usize = 0x004;
const STATE_VALID: u32 = 1 << 2;
const STATE_MASK: u32 = 0x3;
const RESET_STATE: u32 = 0;
const RUN_STATE: u32 = 1;
const MASTER_READY: u32 = 1 << 4;
const IO_MODE: usize = 0x008;
const REPACK: u32 = 1 << 14 | 1 << 15;
const SOFTWARE_RESET: usize = 0x00c;
const OPERATIONAL: usize = 0x018;
const OUTPUT_NOT_EMPTY: u32 = 1 << 4;
const INPUT_NOT_EMPTY: u32 = 1 << 5;
const ERROR_FLAGS: usize = 0x01c;
const OUTPUT_COUNT: usize = 0x100;
const OUTPUT_FIFO: usize = 0x110;
const WRITE_COUNT: usize = 0x150;
const INPUT_COUNT: usize = 0x200;
const READ_COUNT: usize = 0x208;
const INPUT_FIFO: usize = 0x218;
const CLOCK_CONTROL: usize = 0x400;
const I2C_STATUS: usize = 0x404;
const I2C_ERRORS: u32 = 0x0380_00fc;
const NOT_ACKNOWLEDGED: u32 = 1 << 3;
const BUS_ACTIVE: u32 = 1 << 8;
const MASTER_GENERATION: usize = 0x408;
const START: u32 = 1 << 8;
const DATA: u32 = 2 << 8;
const STOP: u32 = 3 << 8;
const RECEIVE: u32 = 4 << 8;
const HIGH_TAG_SHIFT: u32 = 16;
const LONGEST_CHUNK: usize = 14;
const REFERENCE_HZ: u32 = 19_200_000;
const STANDARD_HZ: u32 = 100_000;
const HIGH_SPEED_DIVIDER: u32 = 3;

/// One controller, through its registers in `regs`.
#[derive(Debug)]
pub struct QupI2c<R: RegisterIo> {
    regs: R,
}

impl<R: RegisterIo> QupI2c<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    fn wait(&self, ready: &dyn Fn(&R) -> bool, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        loop {
            if ready(&self.regs) {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    fn enter(&self, state: u32, keep_waiting: &mut dyn FnMut() -> bool) -> Result<(), I2cError> {
        if !self.wait(&|regs| regs.read32(STATE) & STATE_VALID != 0, keep_waiting) {
            return Err(I2cError::TimedOut);
        }
        self.regs.write32(STATE, state);
        let reached = self.wait(
            &|regs| {
                let current = regs.read32(STATE);
                current & STATE_VALID != 0 && current & STATE_MASK == state
            },
            keep_waiting,
        );
        reached.then_some(()).ok_or(I2cError::TimedOut)
    }

    fn reset(&self, keep_waiting: &mut dyn FnMut() -> bool) -> Result<(), I2cError> {
        self.regs.write32(SOFTWARE_RESET, 1);
        self.enter(RESET_STATE, keep_waiting)?;
        let fast_divider = REFERENCE_HZ / STANDARD_HZ / 2 - 3;
        self.regs
            .write32(CLOCK_CONTROL, HIGH_SPEED_DIVIDER << 8 | fast_divider & 0xff);
        self.regs.write32(MASTER_GENERATION, 0);
        Ok(())
    }

    fn configure(&self, tags: usize, received: usize) {
        let mut config = MINI_CORE_I2C | TAG_WORD_BITS;
        self.regs.write32(OUTPUT_COUNT, 0);
        self.regs.write32(WRITE_COUNT, tags as u32);
        self.regs.write32(INPUT_COUNT, 0);
        match received {
            0 => config |= NO_INPUT,
            count => self.regs.write32(READ_COUNT, count as u32),
        }
        self.regs.write32(CONFIG, config);
        self.regs.write32(IO_MODE, REPACK);
    }

    fn queue(&self, tags: &[u32]) {
        for pair in tags.chunks(2) {
            let low = pair[0];
            let high = pair.get(1).copied().unwrap_or(0);
            self.regs
                .write32(OUTPUT_FIFO, high << HIGH_TAG_SHIFT | low);
        }
    }

    fn finish(&self, keep_waiting: &mut dyn FnMut() -> bool) -> Result<(), I2cError> {
        let drained = self.wait(
            &|regs| regs.read32(OPERATIONAL) & OUTPUT_NOT_EMPTY == 0,
            keep_waiting,
        );
        let status = self.regs.read32(I2C_STATUS);
        if status & NOT_ACKNOWLEDGED != 0 || self.regs.read32(ERROR_FLAGS) != 0 {
            return Err(I2cError::NotAcknowledged(status));
        }
        if status & I2C_ERRORS != 0 {
            return Err(I2cError::NotAcknowledged(status));
        }
        if !drained {
            return Err(I2cError::TimedOut);
        }
        Ok(())
    }

    fn write_message(
        &self,
        address: u8,
        bytes: &[u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), I2cError> {
        let mut tags = [0u32; LONGEST_CHUNK + 1];
        tags[0] = START | u32::from(address) << 1;
        for (index, &byte) in bytes.iter().enumerate() {
            let kind = match index + 1 == bytes.len() {
                true => STOP,
                false => DATA,
            };
            tags[index + 1] = kind | u32::from(byte);
        }
        let tags = &tags[..=bytes.len()];
        self.configure(tags.len(), 0);
        self.enter(RUN_STATE, keep_waiting)?;
        self.queue(tags);
        let finished = self.finish(keep_waiting);
        self.enter(RESET_STATE, keep_waiting)?;
        finished
    }

    fn read_message(
        &self,
        address: u8,
        out: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), I2cError> {
        let tags = [
            START | u32::from(address) << 1 | 1,
            RECEIVE | out.len() as u32,
        ];
        self.configure(tags.len(), out.len());
        self.enter(RUN_STATE, keep_waiting)?;
        self.queue(&tags);
        self.finish(keep_waiting)?;
        let mut word = 0;
        for (index, byte) in out.iter_mut().enumerate() {
            if index % 2 == 0 {
                if !self.wait(
                    &|regs| regs.read32(OPERATIONAL) & INPUT_NOT_EMPTY != 0,
                    keep_waiting,
                ) {
                    return Err(I2cError::TimedOut);
                }
                word = self.regs.read32(INPUT_FIFO);
                *byte = word as u8;
            } else {
                *byte = (word >> HIGH_TAG_SHIFT) as u8;
            }
        }
        self.enter(RESET_STATE, keep_waiting)
    }
}

impl<R: RegisterIo> I2cBus for QupI2c<R> {
    fn transfer(
        &mut self,
        address: u16,
        ten_bit: bool,
        write: &[u8],
        read: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), I2cError> {
        let too_long = write.len() > LONGEST_CHUNK || read.len() > LONGEST_CHUNK;
        if ten_bit || address > 0x7f || (write.is_empty() && read.is_empty()) || too_long {
            return Err(I2cError::Invalid);
        }
        self.reset(keep_waiting)?;
        if !self.wait(&|regs| regs.read32(STATE) & MASTER_READY != 0, keep_waiting) {
            return Err(I2cError::TimedOut);
        }
        let address = address as u8;
        if !write.is_empty() {
            self.write_message(address, write, keep_waiting)?;
        }
        if !read.is_empty() {
            self.read_message(address, read, keep_waiting)?;
        }
        let idle = self.wait(&|regs| regs.read32(I2C_STATUS) & BUS_ACTIVE == 0, keep_waiting);
        idle.then_some(()).ok_or(I2cError::TimedOut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    fn ready() -> FakeRegs {
        let regs = FakeRegs::default();
        let states = [
            STATE_VALID,
            STATE_VALID,
            STATE_VALID | MASTER_READY,
            STATE_VALID,
            STATE_VALID | RUN_STATE,
            STATE_VALID,
            STATE_VALID,
        ];
        regs.script_reads(STATE, &states);
        regs
    }

    #[test]
    fn a_register_write_queues_start_then_data_then_stop_tags() {
        let mut bus = QupI2c::new(ready());
        bus.transfer(0x39, false, &[0x41, 0x10], &mut [], &mut || false)
            .unwrap();
        let writes = bus.regs.writes();
        assert!(writes.contains(&(OUTPUT_FIFO, (DATA | 0x41) << 16 | START | 0x72)));
        assert!(writes.contains(&(OUTPUT_FIFO, STOP | 0x10)));
        assert!(writes.contains(&(WRITE_COUNT, 3)));
        assert!(writes.contains(&(CLOCK_CONTROL, 3 << 8 | 93)));
    }

    #[test]
    fn a_refused_byte_is_reported() {
        let regs = ready();
        regs.script_reads(I2C_STATUS, &[NOT_ACKNOWLEDGED]);
        let mut bus = QupI2c::new(regs);
        let result = bus.transfer(0x39, false, &[0x41], &mut [], &mut || false);
        assert!(matches!(result, Err(I2cError::NotAcknowledged(_))));
    }
}
