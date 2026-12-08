//! A Rockchip GPIO bank (`rockchip,gpio-bank`, the RK3288's and RK3399's first version) driven as
//! outputs (#222): a panel's enable and reset lines and a regulator's switch. Each bank has 32
//! pins, one bit each in its data and direction registers.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the banks.
pub const COMPATIBLE: &[u8] = b"rockchip,gpio-bank";

const DATA: usize = 0x00;
const DIRECTION: usize = 0x04;
const PINS: u32 = 32;

/// One bank, through its registers in `regs`.
#[derive(Debug)]
pub struct RockchipGpio<R: RegisterIo> {
    regs: R,
}

impl<R: RegisterIo> RockchipGpio<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    /// Drives `pin` as an output at `high`: false for a pin the bank does not have.
    pub fn drive(&self, pin: u32, high: bool) -> bool {
        if pin >= PINS {
            return false;
        }
        let bit = 1u32 << pin;
        let data = self.regs.read32(DATA) & !bit;
        self.regs
            .write32(DATA, data | u32::from(high) << pin);
        let direction = self.regs.read32(DIRECTION);
        self.regs.write32(DIRECTION, direction | bit);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_pin_is_set_before_it_becomes_an_output() {
        let regs = FakeRegs::default();
        regs.script_reads(DATA, &[1 << 3]);
        let bank = RockchipGpio::new(regs);
        assert!(bank.drive(22, true));
        assert!(!bank.drive(32, true));
        assert_eq!(
            bank.regs.writes(),
            vec![(DATA, 1 << 3 | 1 << 22), (DIRECTION, 1 << 22)]
        );
    }
}
