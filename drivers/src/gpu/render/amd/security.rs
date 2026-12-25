//! AMD's security processor. Every other processor of the GPU runs only firmware that this one
//! has checked: its first program loads its own system part by part, unless the machine's
//! firmware did already, and then it takes commands from a ring in memory.

use super::firmware::{Image, Part, load};
use super::registers::{Block, Pause, Register, Registers};
use super::window::{SECURITY_ANSWER, SECURITY_COMMAND, SECURITY_RING, STAGING, Window};
use crate::io::RegisterIo;
use core::ops::Range;

const FIRST_COMMAND: Register = Register(0x63, 0);
const FIRST_ADDRESS: Register = Register(0x64, 0);
const RING_COMMAND: Register = Register(0x80, 0);
const RING_WRITTEN: Register = Register(0x83, 0);
const RING_LOW: Register = Register(0x85, 0);
const RING_HIGH: Register = Register(0x86, 0);
const RING_BYTES: Register = Register(0x87, 0);
const IS_ALIVE: Register = Register(0x91, 0);

const READY: u32 = 1 << 31;
const RING_READY_MASK: u32 = 0x8000_FFFF;
const MAKE_RING: u32 = 0x2_0000;
const FRAME_WORDS: u32 = 16;
const LOAD_US: u32 = 5_000_000;
const COMMAND_US: u32 = 10_000_000;
const SETTLE_US: u32 = 20_000;

const SET_PROTECTED: u32 = 5;
const LOAD_PART: u32 = 6;
const LOAD_LIST: u32 = 0x20;
const START_LISTS: u32 = 0x21;
const PROTECTED_HAS_PHYSICAL: u32 = 1 << 1;
/// Words of a command: its number, its own words, and where the answer is.
const COMMAND_NUMBER: u64 = 2;
const COMMAND_BODY: u64 = 7;
const ANSWER_STATUS: u64 = 864 / 4;
const ANSWER_PROTECTED_BYTES: u64 = 864 / 4 + 4;
const PROTECTED_BOUNDARY: u64 = 1 << 20;

/// What went wrong with the security processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityError {
    /// It didn't take a part of its own system.
    Load(u32),
    /// It has no ring.
    Ring,
    /// It didn't answer a command.
    Silent(u32),
    /// It refused a command: the command and what it said.
    Refused(u32, u32),
    /// A part is larger than the memory for it.
    TooLarge,
}

/// The processor, with its ring.
#[derive(Debug)]
pub struct Processor {
    window: Window,
    answers: u32,
}

impl Processor {
    /// Has its own system running, and its ring.
    ///
    /// # Errors
    /// Where it doesn't answer in time.
    pub fn start<R: RegisterIo>(
        registers: &Registers<R>,
        window: Window,
        system: Option<(&Image<'_>, &[(u32, Range<usize>)])>,
        flush: &dyn Fn(),
        pause: &mut dyn Pause,
    ) -> Result<Self, SecurityError> {
        let block = Block::Security;
        if let Some((image, steps)) = system
            && registers.read(block, IS_ALIVE) == 0
        {
            for (command, range) in steps {
                if range.len() as u64 > STAGING.bytes {
                    return Err(SecurityError::TooLarge);
                }
                let error = SecurityError::Load(*command);
                let is_ready = |word: u32| word & READY != 0;
                if !registers.wait(block, FIRST_COMMAND, LOAD_US, pause, is_ready) {
                    return Err(error);
                }
                window.clear(STAGING);
                window.fill(STAGING, &image.bytes()[range.clone()]);
                flush();
                let megabyte = (window.address(STAGING, 0) >> 20) as u32;
                registers.write(block, FIRST_ADDRESS, megabyte);
                registers.write(block, FIRST_COMMAND, *command);
                pause.microseconds(SETTLE_US);
                let is_done = match *command {
                    load::SYSTEM => {
                        registers.wait(block, IS_ALIVE, LOAD_US, pause, |word| word != 0)
                    }
                    _ => registers.wait(block, FIRST_COMMAND, LOAD_US, pause, is_ready),
                };
                if !is_done {
                    return Err(error);
                }
            }
        }
        window.clear(SECURITY_RING);
        window.clear(SECURITY_ANSWER);
        flush();
        let is_ready = |word: u32| word & READY != 0;
        if !registers.wait(block, RING_COMMAND, LOAD_US, pause, is_ready) {
            return Err(SecurityError::Ring);
        }
        let address = window.address(SECURITY_RING, 0);
        registers.write(block, RING_LOW, address as u32);
        registers.write(block, RING_HIGH, (address >> 32) as u32);
        registers.write(block, RING_BYTES, SECURITY_RING.bytes as u32);
        registers.write(block, RING_COMMAND, MAKE_RING);
        pause.microseconds(SETTLE_US);
        let is_made = |word: u32| word & RING_READY_MASK == READY;
        match registers.wait(block, RING_COMMAND, LOAD_US, pause, is_made) {
            true => Ok(Self { window, answers: 0 }),
            false => Err(SecurityError::Ring),
        }
    }

    /// Hands over a command and waits for its answer.
    fn command<R: RegisterIo>(
        &mut self,
        registers: &Registers<R>,
        number: u32,
        body: &[u32],
        flush: &dyn Fn(),
        pause: &mut dyn Pause,
    ) -> Result<(), SecurityError> {
        let window = self.window;
        window.clear(SECURITY_COMMAND);
        window.write(SECURITY_COMMAND, COMMAND_NUMBER, number);
        for (place, word) in (COMMAND_BODY..).zip(body) {
            window.write(SECURITY_COMMAND, place, *word);
        }
        self.answers += 1;
        let words = (SECURITY_RING.bytes / 4) as u32;
        let written = registers.read(Block::Security, RING_WRITTEN) % words;
        let command = window.address(SECURITY_COMMAND, 0);
        let answer = window.address(SECURITY_ANSWER, 0);
        let frame = [
            command as u32,
            (command >> 32) as u32,
            0,
            answer as u32,
            (answer >> 32) as u32,
            self.answers,
        ];
        let start = u64::from(written / FRAME_WORDS * FRAME_WORDS);
        for place in 0..FRAME_WORDS as usize {
            let word = frame.get(place).copied().unwrap_or(0);
            window.write(SECURITY_RING, start + place as u64, word);
        }
        flush();
        let next = (start as u32 + FRAME_WORDS) % words;
        registers.write(Block::Security, RING_WRITTEN, next);
        const STEP_US: u32 = 50;
        for _ in 0..COMMAND_US / STEP_US {
            if window.read(SECURITY_ANSWER, 0) == self.answers {
                return match window.read(SECURITY_COMMAND, ANSWER_STATUS) {
                    0 => Ok(()),
                    status => Err(SecurityError::Refused(number, status)),
                };
            }
            pause.microseconds(STEP_US);
        }
        Err(SecurityError::Silent(number))
    }

    fn stage(&self, bytes: &[u8]) -> Result<u64, SecurityError> {
        if bytes.len() as u64 > STAGING.bytes {
            return Err(SecurityError::TooLarge);
        }
        self.window.fill(STAGING, bytes);
        Ok(self.window.address(STAGING, 0))
    }

    /// Hands over the list of parts; how many bytes of protected memory they need.
    ///
    /// # Errors
    /// Where it refuses or doesn't answer.
    pub fn load_list<R: RegisterIo>(
        &mut self,
        registers: &Registers<R>,
        list: &[u8],
        flush: &dyn Fn(),
        pause: &mut dyn Pause,
    ) -> Result<u64, SecurityError> {
        let address = self.stage(list)?;
        let body = [address as u32, (address >> 32) as u32, list.len() as u32];
        self.command(registers, LOAD_LIST, &body, flush, pause)?;
        let bytes = self.window.read(SECURITY_COMMAND, ANSWER_PROTECTED_BYTES);
        Ok(u64::from(bytes).next_multiple_of(PROTECTED_BOUNDARY))
    }

    /// Gives it memory that only it writes: its address without an address space and in video
    /// memory as the page tables name it.
    ///
    /// # Errors
    /// Where it refuses or doesn't answer.
    pub fn set_protected<R: RegisterIo>(
        &mut self,
        registers: &Registers<R>,
        address: u64,
        physical: u64,
        bytes: u64,
        flush: &dyn Fn(),
        pause: &mut dyn Pause,
    ) -> Result<(), SecurityError> {
        let body = [
            address as u32,
            (address >> 32) as u32,
            bytes as u32,
            PROTECTED_HAS_PHYSICAL,
            physical as u32,
            (physical >> 32) as u32,
        ];
        self.command(registers, SET_PROTECTED, &body, flush, pause)
    }

    /// Has a part of a file checked and loaded.
    ///
    /// # Errors
    /// Where it refuses or doesn't answer.
    pub fn load<R: RegisterIo>(
        &mut self,
        registers: &Registers<R>,
        image: &Image<'_>,
        part: &Part,
        flush: &dyn Fn(),
        pause: &mut dyn Pause,
    ) -> Result<(), SecurityError> {
        let bytes = &image.bytes()[part.range.clone()];
        let address = self.stage(bytes)?;
        let body = [
            address as u32,
            (address >> 32) as u32,
            bytes.len() as u32,
            part.kind,
        ];
        self.command(registers, LOAD_PART, &body, flush, pause)
    }

    /// Starts the controller of lists, which starts the graphics engine from what was loaded.
    ///
    /// # Errors
    /// Where it refuses or doesn't answer.
    pub fn start_lists<R: RegisterIo>(
        &mut self,
        registers: &Registers<R>,
        flush: &dyn Fn(),
        pause: &mut dyn Pause,
    ) -> Result<(), SecurityError> {
        self.command(registers, START_LISTS, &[], flush, pause)
    }
}
