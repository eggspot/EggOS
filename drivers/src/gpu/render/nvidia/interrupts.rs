//! Which interrupts of the GPU the driver wants, and how it answers them: those that programs'
//! submissions end with, and GSP-RM's when it says something by itself.

use super::rm::Interrupt;
use crate::io::RegisterIo;
use alloc::collections::BTreeMap;

const PENDING: usize = 0xB8_1000;
const ENABLE: usize = 0xB8_1200;
const ENABLE_ALL: usize = 0xB8_1608;
const DISABLE_ALL: usize = 0xB8_1610;
const EVERY_PART: u32 = 0xF;

/// The numbers of engines among those that interrupt.
const FIRST_COPY: u32 = 15;
const COPIES: u32 = 10;
const GSP: u32 = 49;
const DRAWING: u32 = 82;

/// The driver's interrupts: the bits of each word of 32 that has some.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interrupts {
    wanted: BTreeMap<usize, u32>,
    firmware: Option<u32>,
}

impl Interrupts {
    pub fn new(all: &[Interrupt]) -> Self {
        const NONE: u32 = u32::MAX;
        let mut wanted = BTreeMap::new();
        let mut firmware = None;
        for one in all {
            let own = match one.engine {
                GSP => {
                    firmware = Some(one.waited_for).filter(|&number| number != NONE);
                    one.waited_for
                }
                DRAWING => one.asked_for,
                copy if (FIRST_COPY..FIRST_COPY + COPIES).contains(&copy) => one.asked_for,
                _ => NONE,
            };
            if own != NONE {
                *wanted.entry(own as usize / 32).or_default() |= 1 << (own % 32);
            }
        }
        Self { wanted, firmware }
    }

    /// Has the GPU interrupt from now on.
    pub fn start(&self, registers: &impl RegisterIo) {
        for (&word, &bits) in &self.wanted {
            registers.write32(PENDING + word * 4, bits);
            registers.write32(ENABLE + word * 4, bits);
        }
        Self::listen(registers);
    }

    fn listen(registers: &impl RegisterIo) {
        const NEXT_MESSAGE: usize = 0x8_8704;
        registers.write32(NEXT_MESSAGE, 0);
        registers.write32(ENABLE_ALL, EVERY_PART);
    }

    /// Answers those that are there, so that the next ones come.
    pub fn answer(&self, registers: &impl RegisterIo) {
        const FIRMWARE_ANSWER: usize = 0x11_0004;
        const HAS_MESSAGES: u32 = 1 << 6;
        registers.write32(DISABLE_ALL, EVERY_PART);
        for (&word, &bits) in &self.wanted {
            let pending = registers.read32(PENDING + word * 4) & bits;
            if pending == 0 {
                continue;
            }
            let is_firmware =
                |number: u32| number as usize / 32 == word && pending & 1 << (number % 32) != 0;
            if self.firmware.is_some_and(is_firmware) {
                registers.write32(FIRMWARE_ANSWER, HAS_MESSAGES);
            }
            registers.write32(PENDING + word * 4, pending);
        }
        Self::listen(registers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn only_wanted_interrupts_are_answered() {
        let one = |engine, waited_for, asked_for| Interrupt {
            engine,
            waited_for,
            asked_for,
        };
        let own = Interrupts::new(&[
            one(GSP, 130, u32::MAX),
            one(DRAWING, 40, 3),
            one(FIRST_COPY + 2, 41, 5),
            one(60, 9, 10),
        ]);
        assert_eq!(own.wanted, BTreeMap::from([(0, 1 << 3 | 1 << 5), (4, 4)]));
        let registers = FakeRegs::default();
        registers.script_reads(PENDING, &[1 << 5 | 1 << 10]);
        registers.script_reads(PENDING + 16, &[4]);
        own.answer(&registers);
        assert_eq!(
            registers.writes(),
            [
                (DISABLE_ALL, 0xF),
                (PENDING, 1 << 5),
                (0x11_0004, 0x40),
                (PENDING + 16, 4),
                (0x8_8704, 0),
                (ENABLE_ALL, 0xF),
            ]
        );
    }
}
