//! Rockchip's I2C controller (`rockchip,rk3399-i2c` and its kin, #222), polled: enough for a
//! PMIC's registers. A transfer starts, sends the target's address and up to 31 bytes from the
//! transmit buffer, or, for a write of up to three register bytes followed by a read, lets the
//! controller send the address and register itself before it reads up to 32 bytes into the
//! receive buffer; then it stops. Each step ends with its bit in the pending-interrupt register,
//! and a refused byte raises `NAKRCV`.

use super::{I2cBus, I2cError};
use crate::io::RegisterIo;

/// The device tree `compatible` strings of the controllers.
pub const COMPATIBLE: [&[u8]; 3] = [
    b"rockchip,rk3399-i2c",
    b"rockchip,rk3288-i2c",
    b"rockchip,rk3568-i2c",
];

const CONTROL: usize = 0x00;
const ENABLED: u32 = 1 << 0;
const MODE_TRANSMIT: u32 = 0;
const MODE_REGISTER_RECEIVE: u32 = 1 << 1;
const MODE_MASK: u32 = 0b11 << 1;
const START: u32 = 1 << 3;
const STOP: u32 = 1 << 4;
const LAST_NACK: u32 = 1 << 5;
const STOP_ON_NACK: u32 = 1 << 6;
const TUNING_MASK: u32 = 0xff << 8;
const CLOCK_DIVIDER: usize = 0x04;
const RECEIVE_ADDRESS: usize = 0x08;
const RECEIVE_REGISTER: usize = 0x0c;
const ADDRESS_VALID_SHIFT: u32 = 24;
const TRANSMIT_COUNT: usize = 0x10;
const RECEIVE_COUNT: usize = 0x14;
const PENDING: usize = 0x1c;
const BYTES_SENT: u32 = 1 << 2;
const BYTES_RECEIVED: u32 = 1 << 3;
const STARTED: u32 = 1 << 4;
const STOPPED: u32 = 1 << 5;
const NOT_ACKNOWLEDGED: u32 = 1 << 6;
const ALL_PENDING: u32 = 0x7f;
const TRANSMIT_BUFFER: usize = 0x100;
const RECEIVE_BUFFER: usize = 0x200;
const BUFFER_BYTES: usize = 32;
const REGISTER_BYTES: usize = 3;
const STANDARD_DIVIDER_AT_200_MHZ: u32 = 124 << 16 | 124;

/// One controller, through its registers in `regs`.
#[derive(Debug)]
pub struct RockchipI2c<R: RegisterIo> {
    regs: R,
}

impl<R: RegisterIo> RockchipI2c<R> {
    /// The controller; keeps the firmware's clock divider, or sets 100 kHz from a 200 MHz
    /// input clock when there is none.
    pub fn new(regs: R) -> Self {
        if regs.read32(CLOCK_DIVIDER) == 0 {
            regs.write32(CLOCK_DIVIDER, STANDARD_DIVIDER_AT_200_MHZ);
        }
        Self { regs }
    }

    fn wait(&self, bit: u32, keep_waiting: &mut dyn FnMut() -> bool) -> Result<(), I2cError> {
        loop {
            let pending = self.regs.read32(PENDING);
            if pending & NOT_ACKNOWLEDGED != 0 {
                self.regs.write32(PENDING, ALL_PENDING);
                return Err(I2cError::NotAcknowledged(pending));
            }
            if pending & bit != 0 {
                self.regs.write32(PENDING, bit);
                return Ok(());
            }
            if !keep_waiting() {
                return Err(I2cError::TimedOut);
            }
            core::hint::spin_loop();
        }
    }

    fn start(&self, mode: u32, keep_waiting: &mut dyn FnMut() -> bool) -> Result<u32, I2cError> {
        self.regs.write32(PENDING, ALL_PENDING);
        let tuning = self.regs.read32(CONTROL) & TUNING_MASK;
        let control = tuning | ENABLED | mode | STOP_ON_NACK;
        self.regs.write32(CONTROL, control | START);
        self.wait(STARTED, keep_waiting)?;
        self.regs.write32(CONTROL, control);
        Ok(control)
    }

    fn stop(&self, control: u32, keep_waiting: &mut dyn FnMut() -> bool) -> Result<(), I2cError> {
        self.regs.write32(CONTROL, control | STOP);
        let stopped = self.wait(STOPPED, keep_waiting);
        self.regs
            .write32(CONTROL, control & TUNING_MASK);
        stopped
    }

    fn fill_transmit(&self, bytes: &[u8]) {
        for (index, word) in bytes.chunks(4).enumerate() {
            let value = word
                .iter()
                .enumerate()
                .fold(0u32, |value, (shift, &byte)| value | u32::from(byte) << (8 * shift));
            self.regs.write32(TRANSMIT_BUFFER + 4 * index, value);
        }
    }

    fn write_only(
        &self,
        address: u8,
        write: &[u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), I2cError> {
        if write.len() >= BUFFER_BYTES {
            return Err(I2cError::Invalid);
        }
        let control = self.start(MODE_TRANSMIT, keep_waiting)?;
        let mut packet = [0u8; BUFFER_BYTES];
        packet[0] = address << 1;
        packet[1..=write.len()].copy_from_slice(write);
        self.fill_transmit(&packet[..=write.len()]);
        self.regs
            .write32(TRANSMIT_COUNT, write.len() as u32 + 1);
        let sent = self.wait(BYTES_SENT, keep_waiting);
        let stopped = self.stop(control, keep_waiting);
        sent.and(stopped)
    }

    fn register_read(
        &self,
        address: u8,
        register: &[u8],
        read: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), I2cError> {
        if register.len() > REGISTER_BYTES || read.len() > BUFFER_BYTES || read.is_empty() {
            return Err(I2cError::Invalid);
        }
        let mut register_value = 0u32;
        for (index, &byte) in register.iter().enumerate() {
            let valid = 1 << (ADDRESS_VALID_SHIFT + index as u32);
            register_value |= u32::from(byte) << (8 * index) | valid;
        }
        self.regs.write32(
            RECEIVE_ADDRESS,
            u32::from(address) << 1 | 1 | 1 << ADDRESS_VALID_SHIFT,
        );
        self.regs.write32(RECEIVE_REGISTER, register_value);
        let control = self.start(MODE_REGISTER_RECEIVE, keep_waiting)?;
        let reading = control & !MODE_MASK | MODE_REGISTER_RECEIVE | LAST_NACK;
        self.regs.write32(CONTROL, reading);
        self.regs.write32(RECEIVE_COUNT, read.len() as u32);
        let received = self.wait(BYTES_RECEIVED, keep_waiting);
        if received.is_ok() {
            for (index, byte) in read.iter_mut().enumerate() {
                let word = self.regs.read32(RECEIVE_BUFFER + 4 * (index / 4));
                *byte = (word >> (8 * (index % 4))) as u8;
            }
        }
        let stopped = self.stop(control, keep_waiting);
        received.and(stopped)
    }
}

impl<R: RegisterIo> I2cBus for RockchipI2c<R> {
    fn transfer(
        &mut self,
        address: u16,
        ten_bit: bool,
        write: &[u8],
        read: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), I2cError> {
        if ten_bit || address > 0x7f || (write.is_empty() && read.is_empty()) {
            return Err(I2cError::Invalid);
        }
        match read.is_empty() {
            true => self.write_only(address as u8, write, keep_waiting),
            false => self.register_read(address as u8, write, read, keep_waiting),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_register_read_lets_the_controller_send_the_address_and_register() {
        let regs = FakeRegs::default();
        regs.script_reads(CLOCK_DIVIDER, &[0]);
        regs.script_reads(PENDING, &[STARTED, BYTES_RECEIVED, STOPPED]);
        regs.script_reads(RECEIVE_BUFFER, &[0x5a]);
        let mut bus = RockchipI2c::new(regs);
        let mut value = [0u8; 1];
        bus.transfer(0x1b, false, &[0x24], &mut value, &mut || false)
            .unwrap();
        assert_eq!(value, [0x5a]);
        let writes = bus.regs.writes();
        assert!(writes.contains(&(CLOCK_DIVIDER, STANDARD_DIVIDER_AT_200_MHZ)));
        assert!(writes.contains(&(RECEIVE_ADDRESS, 0x1b << 1 | 1 | 1 << 24)));
        assert!(writes.contains(&(RECEIVE_REGISTER, 0x24 | 1 << 24)));
        assert!(writes.contains(&(RECEIVE_COUNT, 1)));
    }

    #[test]
    fn a_write_sends_the_address_first_and_a_refusal_is_reported() {
        let regs = FakeRegs::default();
        regs.script_reads(CLOCK_DIVIDER, &[1]);
        regs.script_reads(PENDING, &[STARTED, NOT_ACKNOWLEDGED, STOPPED]);
        let mut bus = RockchipI2c::new(regs);
        let result = bus.transfer(0x1b, false, &[0x23, 0x60], &mut [], &mut || false);
        assert!(matches!(result, Err(I2cError::NotAcknowledged(_))));
        let writes = bus.regs.writes();
        assert!(writes.contains(&(TRANSMIT_BUFFER, 0x36 | 0x23 << 8 | 0x60 << 16)));
        assert!(writes.contains(&(TRANSMIT_COUNT, 3)));
    }
}
