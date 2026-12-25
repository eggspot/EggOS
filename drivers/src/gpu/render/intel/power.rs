//! Waking the GPU's parts for the driver's own reading and writing, having them sleep when
//! nothing is to be done, and how fast they run.

use super::chips::{Chip, Family};
use super::registers::Registers;
use crate::gpu::render::Pause;
use crate::io::RegisterIo;

const GATE: usize = 0xA188;
const GATE_ANSWER: usize = 0x13_0044;
const GATE_ANSWER_XE: usize = 0xDFC;
const RENDER: usize = 0xA278;
const RENDER_ANSWER: usize = 0xD84;

const SLEEP_CONTROL: usize = 0xA090;
const SLEEP_AFTER: usize = 0xA0AC;
const SLEEP_CONTEXT: usize = 0x8504;
const SPEED_CONTROL: usize = 0xA024;
const SPEED: usize = 0xA008;

/// What the driver knows of the GPU's power.
#[derive(Debug)]
pub struct Power {
    chip: Chip,
    /// Where each part is asked for, and where it answers.
    parts: [(usize, usize); 2],
    is_awake: bool,
    slowest: u32,
    fastest: u32,
}

const WAKE_US: u32 = 50_000;

impl Power {
    pub fn new(chip: Chip) -> Self {
        let answer = if chip.version >= 1270 {
            GATE_ANSWER_XE
        } else {
            GATE_ANSWER
        };
        Self {
            chip,
            parts: [(GATE, answer), (RENDER, RENDER_ANSWER)],
            is_awake: false,
            slowest: 0,
            fastest: 0,
        }
    }

    /// Lets go of whatever was asked for before this driver.
    pub fn forget<R: RegisterIo>(&mut self, io: &R) {
        let bits = if self.chip.version >= 1200 {
            0xEFFF
        } else {
            0xFFFF
        };
        for (ask, _) in self.parts {
            io.write32(ask, bits << 16);
        }
        self.is_awake = false;
    }

    /// Keeps the parts awake; whether they answer.
    pub fn wake<R: RegisterIo>(&mut self, io: &R, pause: &mut dyn Pause) -> bool {
        const STEP_US: u32 = 5;
        const OWN: u32 = 1;
        if self.is_awake {
            return true;
        }
        let mut wait = |answer: usize, wanted: u32| {
            for _ in 0..WAKE_US / STEP_US {
                let word = io.read32(answer);
                if word != !0 && word & OWN == wanted {
                    return true;
                }
                pause.microseconds(STEP_US);
            }
            false
        };
        for (ask, answer) in self.parts {
            if !wait(answer, 0) {
                return false;
            }
            io.write32(ask, OWN << 16 | OWN);
        }
        self.is_awake = self.parts.iter().all(|(_, answer)| wait(*answer, OWN));
        self.is_awake
    }

    pub fn is_awake(&self) -> bool {
        self.is_awake
    }

    /// Lets the parts sleep when they have nothing to do.
    pub fn rest<R: RegisterIo>(&mut self, io: &R) {
        const OWN: u32 = 1;
        if core::mem::take(&mut self.is_awake) {
            for (ask, _) in self.parts {
                io.write32(ask, OWN << 16);
            }
        }
    }

    /// Says when the parts sleep and learns how fast they can run.
    pub fn start<R: RegisterIo>(&mut self, registers: &Registers<R>) {
        self.start_sleep(registers);
        let (slowest, fastest) = self.read_speeds(registers);
        (self.slowest, self.fastest) = (slowest, fastest);
        const BY_DRIVER: u32 = 2 << 9;
        const BY_DRIVER_OLD: u32 = 1 << 11 | 2 << 9 | 1 << 8 | 1 << 7 | 2 << 3 | 2;
        let control = match self.chip.version {
            ..1255 => BY_DRIVER_OLD,
            _ => BY_DRIVER,
        };
        registers.write(0xA070, 10);
        registers.write(SPEED_CONTROL, control);
    }

    fn start_sleep<R: RegisterIo>(&self, registers: &Registers<R>) {
        const BY_HARDWARE: u32 = 1 << 31;
        const COUNTS_IDLE: u32 = 1 << 27;
        const COUNTS_TIME: u32 = 1 << 28;
        const SLEEPS: u32 = 1 << 18;
        if !self.can_sleep(registers) {
            registers.write(SLEEP_CONTROL, 0);
            return;
        }
        if self.chip.version >= 2000 {
            const LATER: u32 = 0x3B_9ACA;
            registers.write(SLEEP_AFTER, LATER);
            registers.write(SLEEP_CONTROL, BY_HARDWARE | COUNTS_TIME | SLEEPS);
            return;
        }
        let is_new = self.chip.version >= 1100;
        let wakes = match self.chip.family {
            _ if is_new => 54 << 16 | 85,
            Family::Skylake => 108 << 16,
            _ => 54 << 16,
        };
        registers.write(0xA09C, wakes);
        if is_new {
            registers.write(0xA0A0, 150);
        }
        registers.write(0xA0A8, 125_000);
        registers.write(SLEEP_AFTER, 25);
        for engine in [0x2000, 0x2_2000] {
            registers.write(engine + 0x54, 10);
        }
        registers.write(0xA0B0, 0);
        registers.write(0xA0B8, if is_new { 50_000 } else { 37_500 });
        if is_new {
            const GATES: usize = 0xA210;
            const GATED_WITH_RENDER: u32 = 0b111;
            const GATED: u32 = 0b110;
            registers.write(0xA0C4, 60);
            registers.write(0xA0C8, 60);
            let gated = match self.chip.version {
                1270.. => GATED,
                _ => GATED_WITH_RENDER,
            };
            registers.write(GATES, gated);
        }
        registers.write(SLEEP_CONTROL, BY_HARDWARE | COUNTS_IDLE | SLEEPS);
    }

    /// Whether the firmware of the machine has set memory aside for what sleeping parts lose.
    fn can_sleep<R: RegisterIo>(&self, registers: &Registers<R>) -> bool {
        const PLACE: usize = 0xD40;
        const START: usize = 0xD48;
        if self.chip.family.is_small_nine() {
            return registers.read(PLACE) & 1 != 0 && registers.read(START) & !0xF != 0;
        }
        true
    }

    /// Skylake's kind can lose what belongs to its sleep: then it has to stay awake.
    pub fn check_sleep<R: RegisterIo>(&self, registers: &Registers<R>) {
        let is_large_nine = self.chip.version < 1100 && !self.chip.family.is_small_nine();
        if is_large_nine && registers.read(SLEEP_CONTEXT) == 0 {
            registers.write(SLEEP_CONTROL, 0);
        }
    }

    /// The slowest and the fastest speed, in steps of 50/3 MHz.
    fn read_speeds<R: RegisterIo>(&self, registers: &Registers<R>) -> (u32, u32) {
        const LIMITS: usize = 0x14_5998;
        const LIMITS_SMALL_NINE: usize = 0x13_8170;
        const LIMITS_XE: usize = 0x13_8000;
        const STEPS: u32 = 3;
        match self.chip.version {
            _ if self.chip.family.is_small_nine() => {
                let word = registers.read(LIMITS_SMALL_NINE);
                (word & 0xFF, word >> 16 & 0xFF)
            }
            ..1270 => {
                let word = registers.read(LIMITS);
                ((word >> 16 & 0xFF) * STEPS, (word & 0xFF) * STEPS)
            }
            _ => {
                let word = registers.read(LIMITS_XE);
                (word >> 16 & 0x1FF, word & 0x1FF)
            }
        }
    }

    /// Runs as fast as it can while there is work: the machine's firmware holds it back where
    /// heat or current ask for it, and the sooner it is done the longer it sleeps.
    pub fn run<R: RegisterIo>(&self, registers: &Registers<R>, is_busy: bool) {
        let speed = if is_busy { self.fastest } else { self.slowest };
        if speed != 0 {
            registers.write(SPEED, speed << 23);
        }
    }
}
