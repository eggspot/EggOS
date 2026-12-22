//! The DDC lines of AMD's DCN 3.x through the display block's own I2C engine (#236): what an
//! HDMI or DVI sink, or one behind a passive DisplayPort adapter, says in its EDID, and its SCDC
//! registers. The engine is one for every line and shared with the display microcontroller: it is
//! asked for, set to a line at 100 kHz, given at most four transactions and a 144-byte buffer
//! that holds their target addresses and data, and handed back.

use super::amd_dcn::{DisplayEngine, Generation};
use super::amd_dp::Wait;
use crate::io::RegisterIo;

const CONTROL: u32 = 0x1e98;
const ARBITRATION: u32 = 0x1e99;
const STATUS: u32 = 0x1e9b;
const LINE_SPEED: u32 = 0x1ea2;
const LINE_SETUP: u32 = 0x1ea3;
const LINE_STRIDE: u32 = 2;
const TRANSACTION: u32 = 0x1eae;
const DATA: u32 = 0x1eb2;
const PAD_MASK: u32 = 0x28d0;
const PAD_STRIDE: u32 = 4;
const PAD_RECEIVER: u32 = 0x28ff;
const PAD_MODE: u32 = 0x291d;
const TIME_BASE: u32 = 0x007b;

const GO: u32 = 1;
const SOFT_RESET: u32 = 1 << 1;
const SEND_RESET: u32 = 1 << 2;
const STATUS_RESET: u32 = 1 << 3;
const LINE_SELECT_SHIFT: u32 = 8;
const LINE_SELECT_MASK: u32 = 0x7 << LINE_SELECT_SHIFT;
const TRANSACTIONS_SHIFT: u32 = 20;
const TRANSACTIONS_MASK: u32 = 0x3 << TRANSACTIONS_SHIFT;
const OWNER_SHIFT: u32 = 2;
const OWNER_MASK: u32 = 0x3;
const OWNER_SOFTWARE: u32 = 1;
const OWNER_OTHER: u32 = 2;
const NO_QUEUE: u32 = 1 << 4;
const ASK_FOR_ENGINE: u32 = 1 << 20;
const DONE_WITH_ENGINE: u32 = 1 << 21;
const RUNS_MASK: u32 = 0x3;
const RUNS_FOR_SOFTWARE: u32 = 1;
const DONE: u32 = 1 << 2;
const FAILED: u32 = 1 << 4 | 1 << 5 | 1 << 7 | 1 << 8;
const THRESHOLD: u32 = 2;
const START_STOP_TIMING: u32 = 2 << 8;
const PRESCALE_SHIFT: u32 = 16;
const SPEED_FIELDS: u32 = 0xffff_0303;
const RESET_LENGTH_10: u32 = 1 << 2;
const LINE_CLOCK_ENABLE: u32 = 1 << 3;
const LINE_ENABLE: u32 = 1 << 6;
const TIME_LIMIT: u32 = 3 << 24;
const SETUP_FIELDS: u32 = 0xffff_ff83;
const TRANSACTION_READS: u32 = 1;
const STOP_ON_NACK: u32 = 1 << 8;
const START: u32 = 1 << 12;
const STOP: u32 = 1 << 13;
const COUNT_SHIFT: u32 = 16;
const DATA_READS: u32 = 1;
const DATA_SHIFT: u32 = 8;
const INDEX_SHIFT: u32 = 16;
const INDEX_WRITE: u32 = 1 << 31;
const PULL_DOWNS: u32 = 1 << 4 | 1 << 12;
const AUX_MODE: u32 = 1 << 16;
const I2C_MODE_SHIFT: u32 = 12;
const RECEIVER_SHIFT: u32 = 10;
const RECEIVER_MASK: u32 = 0x3;
const RECEIVER_I2C: u32 = 1;
const TIME_BASE_MASK: u32 = 0x7f;
const TIME_BASE_DIVIDER_SHIFT: u32 = 8;
const DEFAULT_DIVIDER: u32 = 2;
const SPEED_KHZ: u32 = 100;
const DISCHARGE_US: u32 = 3000;
const PAD_SETTLE_US: u32 = 2000;
const BUFFER_BYTES: usize = 144;

/// One DDC line, its pads switched to I2C and the engine held for it until it is dropped.
pub struct DdcLine<'a, R: RegisterIo> {
    engine: &'a DisplayEngine<R>,
    line: usize,
    wait: &'a mut dyn Wait,
    was_aux: bool,
}

impl<'a, R: RegisterIo> DdcLine<'a, R> {
    /// Opens line `line` (from 0) of `engine`; `None` while something else holds the I2C engine.
    pub fn open(engine: &'a DisplayEngine<R>, line: u8, wait: &'a mut dyn Wait) -> Option<Self> {
        let line = usize::from(line);
        let owner = engine.read_at(ARBITRATION, 0, 0) >> OWNER_SHIFT & OWNER_MASK;
        if owner == OWNER_OTHER {
            return None;
        }
        let was_aux = engine.read_at(PAD_MASK, PAD_STRIDE, line) & AUX_MODE != 0;
        let mut opened = Self {
            engine,
            line,
            wait,
            was_aux,
        };
        opened.set_up().then_some(opened)
    }

    fn update(&self, place: u32, clear: u32, set: u32) {
        let value = self.engine.read_at(place, 0, 0);
        self.engine.write_at(place, 0, 0, value & !clear | set);
    }

    fn update_line(&self, place: u32, clear: u32, set: u32) {
        let value = self.engine.read_at(place, LINE_STRIDE, self.line);
        let value = value & !clear | set;
        self.engine.write_at(place, LINE_STRIDE, self.line, value);
    }

    fn switch_pads_to_i2c(&mut self) {
        let read = |engine: &DisplayEngine<R>, line| engine.read_at(PAD_MASK, PAD_STRIDE, line);
        let pads = read(self.engine, self.line);
        if pads & PULL_DOWNS != PULL_DOWNS {
            self.engine
                .write_at(PAD_MASK, PAD_STRIDE, self.line, pads | PULL_DOWNS);
            self.wait.pause(DISCHARGE_US);
        }
        if self.was_aux {
            self.wait.pause(PAD_SETTLE_US);
            let pads = read(self.engine, self.line) & !AUX_MODE;
            self.engine.write_at(PAD_MASK, PAD_STRIDE, self.line, pads);
        }
        self.update(PAD_MODE, 0, 1 << (I2C_MODE_SHIFT + self.line as u32));
        let receiver = RECEIVER_SHIFT + 2 * self.line as u32;
        self.update(
            PAD_RECEIVER,
            RECEIVER_MASK << receiver,
            RECEIVER_I2C << receiver,
        );
    }

    fn set_up(&mut self) -> bool {
        self.switch_pads_to_i2c();
        self.update(CONTROL, SOFT_RESET, 0);
        if self.engine.generation == Generation::Dcn35 {
            self.update_line(LINE_SETUP, 0, LINE_CLOCK_ENABLE);
        }
        if !self.owns_engine() {
            self.update(ARBITRATION, 0, ASK_FOR_ENGINE);
        }
        if !self.owns_engine() {
            return false;
        }
        let speed = self.prescale() << PRESCALE_SHIFT | START_STOP_TIMING | THRESHOLD;
        self.update_line(LINE_SPEED, SPEED_FIELDS, speed);
        self.update(
            CONTROL,
            GO | SEND_RESET | TRANSACTIONS_MASK | LINE_SELECT_MASK,
            STATUS_RESET | (self.line as u32) << LINE_SELECT_SHIFT,
        );
        self.update_line(
            LINE_SETUP,
            SETUP_FIELDS,
            TIME_LIMIT | RESET_LENGTH_10 | LINE_ENABLE,
        );
        self.update(ARBITRATION, NO_QUEUE, 0);
        true
    }

    fn owns_engine(&self) -> bool {
        let owner = self.engine.read_at(ARBITRATION, 0, 0) >> OWNER_SHIFT & OWNER_MASK;
        owner == OWNER_SOFTWARE
    }

    fn prescale(&self) -> u32 {
        let base = self.engine.read_clock(TIME_BASE, 0);
        let crystal_khz = match self.engine.generation {
            Generation::Dcn2 | Generation::Dcn30 | Generation::Dcn32 => 100_000,
            _ => 48_000,
        };
        let reference_khz = match base & TIME_BASE_MASK {
            0 => crystal_khz,
            megahertz => megahertz * 1000,
        };
        let divider = match base >> TIME_BASE_DIVIDER_SHIFT & TIME_BASE_MASK {
            0 => DEFAULT_DIVIDER,
            divider => divider,
        };
        reference_khz / divider / SPEED_KHZ
    }

    fn queue_byte(&self, byte: u8) {
        let value = u32::from(byte) << DATA_SHIFT;
        self.engine.write_at(DATA, 0, 0, value);
    }

    fn queue(&self, number: u32, reads: bool, bytes: usize, last: bool) {
        let direction = if reads { TRANSACTION_READS } else { 0 };
        let stop = if last { STOP } else { 0 };
        let count = (bytes as u32) << COUNT_SHIFT;
        let value = count | START | stop | STOP_ON_NACK | direction;
        self.engine.write_at(TRANSACTION, 1, number as usize, value);
    }

    fn run(&mut self, transactions: u32) -> bool {
        self.update(CONTROL, 0, STATUS_RESET);
        self.update(
            CONTROL,
            SOFT_RESET | STATUS_RESET | SEND_RESET | GO | TRANSACTIONS_MASK,
            (transactions - 1) << TRANSACTIONS_SHIFT,
        );
        self.update(CONTROL, 0, GO);
        loop {
            let status = self.engine.read_at(STATUS, 0, 0);
            if status & RUNS_MASK != RUNS_FOR_SOFTWARE && status & (DONE | FAILED) != 0 {
                return status & FAILED == 0;
            }
            if !self.wait.keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Reads `out` from `offset` on of the 7-bit target `target`; whether all of it came.
    pub fn read(&mut self, target: u8, offset: u8, out: &mut [u8]) -> bool {
        let sent = [target << 1, offset, target << 1 | 1];
        if out.is_empty() || sent.len() + out.len() > BUFFER_BYTES {
            return false;
        }
        self.queue(0, false, 1, false);
        self.queue(1, true, out.len(), true);
        let first = INDEX_WRITE | u32::from(sent[0]) << DATA_SHIFT;
        self.engine.write_at(DATA, 0, 0, first);
        sent[1..].iter().for_each(|&byte| self.queue_byte(byte));
        if !self.run(2) {
            return false;
        }
        let first = INDEX_WRITE | (sent.len() as u32) << INDEX_SHIFT | DATA_READS;
        self.engine.write_at(DATA, 0, 0, first);
        for byte in out {
            *byte = (self.engine.read_at(DATA, 0, 0) >> DATA_SHIFT) as u8;
        }
        true
    }

    /// Writes `bytes` to the 7-bit target `target`; whether it took them all.
    pub fn write(&mut self, target: u8, bytes: &[u8]) -> bool {
        if bytes.is_empty() || 1 + bytes.len() > BUFFER_BYTES {
            return false;
        }
        self.queue(0, false, bytes.len(), true);
        let first = INDEX_WRITE | u32::from(target << 1) << DATA_SHIFT;
        self.engine.write_at(DATA, 0, 0, first);
        bytes.iter().for_each(|&byte| self.queue_byte(byte));
        self.run(1)
    }
}

impl<R: RegisterIo> Drop for DdcLine<'_, R> {
    fn drop(&mut self) {
        if self.owns_engine() {
            let runs = self.engine.read_at(STATUS, 0, 0) & RUNS_MASK == RUNS_FOR_SOFTWARE;
            let reset = if runs { SOFT_RESET } else { 0 };
            self.update(CONTROL, 0, reset | STATUS_RESET);
            self.update_line(LINE_SETUP, LINE_ENABLE, 0);
            self.update(ARBITRATION, 0, DONE_WITH_ENGINE);
            if self.owns_engine() {
                self.update(ARBITRATION, 0, DONE_WITH_ENGINE);
            }
        }
        if self.was_aux {
            let pads = self.engine.read_at(PAD_MASK, PAD_STRIDE, self.line) | AUX_MODE;
            self.engine.write_at(PAD_MASK, PAD_STRIDE, self.line, pads);
            self.update(PAD_MODE, 1 << (I2C_MODE_SHIFT + self.line as u32), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::amd_pipe::Segments;
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    const PIPES: u32 = 0x34c0;

    #[derive(Default)]
    struct Model {
        registers: HashMap<usize, u32>,
        buffer: Vec<u8>,
        at: usize,
        sink: Vec<u8>,
        taken: Vec<u8>,
        held_by_firmware: bool,
    }

    #[derive(Default)]
    struct Ddc(RefCell<Model>);

    fn at(place: u32) -> usize {
        (PIPES + place) as usize * 4
    }

    impl Model {
        fn run(&mut self) {
            let transaction = |number| self.registers[&at(TRANSACTION + number)];
            let bytes = |number| (transaction(number) >> COUNT_SHIFT) as usize;
            let answers = self.buffer.first() == Some(&0xa0);
            let status = if answers { DONE } else { DONE | 1 << 8 };
            self.registers.insert(at(STATUS), status);
            if !answers {
                return;
            }
            if self.registers[&at(CONTROL)] & TRANSACTIONS_MASK == 0 {
                self.taken = self.buffer[1..=bytes(0)].to_vec();
                return;
            }
            let offset = usize::from(self.buffer[1]);
            let read = self.sink[offset..offset + bytes(1)].to_vec();
            self.buffer.extend(read);
        }
    }

    impl RegisterIo for Ddc {
        fn read8(&self, _: usize) -> u8 {
            unreachable!()
        }
        fn write8(&self, _: usize, _: u8) {
            unreachable!()
        }
        fn read16(&self, _: usize) -> u16 {
            unreachable!()
        }
        fn write16(&self, _: usize, _: u16) {
            unreachable!()
        }

        fn read32(&self, offset: usize) -> u32 {
            let mut model = self.0.borrow_mut();
            if offset == at(DATA) {
                let byte = model.buffer.get(model.at).copied().unwrap_or(0);
                model.at += 1;
                return u32::from(byte) << DATA_SHIFT;
            }
            model.registers.get(&offset).copied().unwrap_or(0)
        }

        fn write32(&self, offset: usize, value: u32) {
            let mut model = self.0.borrow_mut();
            if offset == at(DATA) {
                if value & INDEX_WRITE != 0 {
                    model.at = (value >> INDEX_SHIFT & 0x3ff) as usize;
                }
                if value & DATA_READS == 0 {
                    let kept = model.at;
                    model.buffer.truncate(kept);
                    model.buffer.push((value >> DATA_SHIFT) as u8);
                    model.at += 1;
                }
                return;
            }
            model.registers.insert(offset, value);
            if offset == at(ARBITRATION) {
                let owner = match value {
                    _ if model.held_by_firmware => OWNER_OTHER,
                    _ if value & DONE_WITH_ENGINE != 0 => 0,
                    _ if value & ASK_FOR_ENGINE != 0 => OWNER_SOFTWARE,
                    _ => value >> OWNER_SHIFT & OWNER_MASK,
                };
                model.registers.insert(offset, owner << OWNER_SHIFT);
            }
            if offset == at(CONTROL) && value & GO != 0 {
                model.registers.insert(offset, value & !GO);
                model.run();
            }
        }
    }

    struct Polls(u32);

    impl Wait for Polls {
        fn keep_waiting(&mut self) -> bool {
            self.0 = self.0.saturating_sub(1);
            self.0 > 0
        }

        fn pause(&mut self, _: u32) {}
    }

    fn engine(ddc: &Ddc) -> DisplayEngine<&Ddc> {
        let segments = Segments {
            clocks: 0xc0,
            pipes: PIPES,
            blender: 0x9000,
        };
        DisplayEngine::unlit(ddc, (3, 2, 0), segments).unwrap()
    }

    #[test]
    fn a_block_is_read_at_its_offset_and_the_engine_is_given_back() {
        let ddc = Ddc::default();
        ddc.0.borrow_mut().sink = (0..=255).collect();
        ddc.0
            .borrow_mut()
            .registers
            .insert(at(PAD_MASK + PAD_STRIDE), AUX_MODE);
        let engine = engine(&ddc);
        let mut polls = Polls(100);
        let mut line = DdcLine::open(&engine, 1, &mut polls).unwrap();
        let mut block = [0u8; 128];
        assert!(line.read(0x50, 128, &mut block));
        assert!(block.iter().copied().eq(128..=255));
        assert_eq!(
            ddc.0.borrow().registers[&at(PAD_MASK + PAD_STRIDE)] & AUX_MODE,
            0
        );
        drop(line);
        let model = ddc.0.borrow();
        assert_eq!(model.registers[&at(ARBITRATION)], 0);
        assert_ne!(model.registers[&at(PAD_MASK + PAD_STRIDE)] & AUX_MODE, 0);
    }

    #[test]
    fn a_write_carries_its_bytes_and_a_missing_target_fails() {
        let ddc = Ddc::default();
        let engine = engine(&ddc);
        let mut polls = Polls(100);
        let mut line = DdcLine::open(&engine, 0, &mut polls).unwrap();
        assert!(line.write(0x50, &[0x20, 3]));
        assert_eq!(ddc.0.borrow().taken, [0x20, 3]);
        assert!(!line.write(0x54, &[0x20, 3]));
        assert!(!line.read(0x50, 0, &mut [0u8; 142]));
    }

    #[test]
    fn the_engine_is_not_taken_from_the_firmware() {
        let ddc = Ddc::default();
        ddc.0.borrow_mut().held_by_firmware = true;
        let engine = engine(&ddc);
        assert!(DdcLine::open(&engine, 0, &mut Polls(100)).is_none());
    }
}
