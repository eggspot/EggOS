//! The GPU's interrupts: the driver looks at everything itself when one comes, so here they are
//! only let through and answered.

use super::chips::Chip;
use super::engines::CAUSES;
use super::registers::Registers;
use crate::io::RegisterIo;

const MASTER_OLD: usize = 0x4_4200;
const ENGINES_OLD: usize = 0x4_4300;
const MASTER: usize = 0x19_0010;
const MASTER_CHIP: usize = 0x19_0008;
const BANKS: [usize; 2] = [0x19_0018, 0x19_001C];
const ANSWERS: [usize; 2] = [0x19_0060, 0x19_0064];
const SELECTORS: [usize; 2] = [0x19_0070, 0x19_0074];
const IS_ON: u32 = 1 << 31;

/// Whether there is a switch before the master switch.
const fn has_chip_switch(chip: &Chip) -> bool {
    chip.version >= 1210
}

pub fn start<R: RegisterIo>(registers: &Registers<R>, chip: &Chip) {
    const MASK: usize = 0x4;
    const IDENTITY: usize = 0x8;
    const ENABLE: usize = 0xC;
    let both = CAUSES << 16 | CAUSES;
    let upper = CAUSES << 16;
    if chip.version < 1100 {
        registers.write(ENGINES_OLD + ENABLE, 0);
        for _ in 0..2 {
            registers.write(ENGINES_OLD + IDENTITY, !0);
            registers.read(ENGINES_OLD + IDENTITY);
        }
        registers.write(ENGINES_OLD + ENABLE, both);
        registers.write(ENGINES_OLD + MASK, !both);
        registers.write(MASTER_OLD, registers.read(MASTER_OLD) | IS_ON);
        return;
    }
    const DRAWING_AND_COPIES: usize = 0x19_0030;
    const COMPUTE: usize = 0x19_0048;
    const DRAWING_MASK: usize = 0x19_0090;
    const COPIES_MASK: usize = 0x19_00A0;
    const COMPUTE_MASK: usize = 0x19_0100;
    registers.write(DRAWING_AND_COPIES, both);
    registers.write(DRAWING_MASK, !upper);
    registers.write(COPIES_MASK, !upper);
    if chip.has_compute_engine() {
        registers.write(COMPUTE, upper);
        registers.write(COMPUTE_MASK, !both);
    }
    registers.write(MASTER, IS_ON);
    if has_chip_switch(chip) {
        registers.write(MASTER_CHIP, IS_ON);
    }
}

/// Answers what there is, so that the next one interrupts again.
pub fn answer<R: RegisterIo>(registers: &Registers<R>, chip: &Chip) {
    const IDENTITY: usize = ENGINES_OLD + 8;
    if chip.version < 1100 {
        let master = registers.read(MASTER_OLD);
        registers.write(MASTER_OLD, master & !IS_ON);
        let causes = registers.read(IDENTITY);
        if causes != 0 {
            registers.write(IDENTITY, causes);
        }
        registers.write(MASTER_OLD, IS_ON);
        return;
    }
    if has_chip_switch(chip) {
        registers.write(MASTER_CHIP, 0);
        let causes = registers.read(MASTER_CHIP);
        if causes != 0 {
            registers.write(MASTER_CHIP, causes);
        }
    }
    registers.write(MASTER, 0);
    let master = registers.read(MASTER);
    for bank in (0..2).filter(|bank| master & 1 << bank != 0) {
        let causes = registers.read(BANKS[bank]);
        for bit in (0..32).filter(|bit| causes & 1 << bit != 0) {
            const POLLS: u32 = 100;
            const IS_THERE: u32 = 1 << 31;
            registers.write(SELECTORS[bank], 1 << bit);
            for _ in 0..POLLS {
                let answer = registers.read(ANSWERS[bank]);
                if answer & IS_THERE != 0 {
                    registers.write(ANSWERS[bank], answer);
                    break;
                }
            }
        }
        registers.write(BANKS[bank], causes);
    }
    registers.write(MASTER, IS_ON);
    if has_chip_switch(chip) {
        registers.write(MASTER_CHIP, IS_ON);
    }
}
