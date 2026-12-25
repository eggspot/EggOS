//! AMD's power processor. It sets clocks and voltages by the load once it knows what the board
//! can take, which is in a table from the video BIOS, from its own firmware's file or from
//! itself, and which part of its work it may do. The graphics engine's own power is never cut:
//! the driver reaches its registers at any time.

use super::firmware::Image;
use super::registers::{Block, Pause, Register, Registers};
use super::window::{POWER_TABLE, Window};
use crate::io::RegisterIo;
use alloc::vec::Vec;

const ANSWER_US: u32 = 2_000_000;
const DONE: u32 = 1;

mod message {
    pub const TEST: u32 = 0x1;
    pub const ALLOW_LOW: u32 = 0x4;
    pub const ALLOW_HIGH: u32 = 0x5;
    pub const ENABLE_ALL: u32 = 0x6;
    pub const TABLE_HIGH: u32 = 0xE;
    pub const TABLE_LOW: u32 = 0xF;
    pub const TABLE_FROM_IT: u32 = 0x12;
    pub const TABLE_TO_IT: u32 = 0x13;
}

/// The messages that a processor's own power firmware needs from a driver.
mod processor_message {
    pub const POWER_UP_RENOIR: u32 = 0x6;
    pub const KEEP_ON_RENOIR: u32 = 0x8;
    pub const KEEP_ON: u32 = 0x5;
    pub const START_ENGINE: u32 = 0x16;
}

const TABLE_POWER: u32 = 0;
const TABLE_ALL: u32 = 1;

/// Where the video BIOS lists its tables, and the numbers of two of them.
const BIOS_HEADER: usize = 0x48;
const BIOS_DATA_LIST: usize = 32;
const BIOS_FIRMWARE: usize = 4;
const BIOS_POWER: usize = 15;
const BIOS_BOARD: usize = 2;
/// Where the firmware's table says which power table is the board's, from its third version on.
const BIOS_TABLE_NUMBER: usize = 60;
const BIOS_TABLE_REVISION: u8 = 3;

/// A table of the video BIOS, by its place in the list.
fn bios_table(bios: &[u8], place: usize) -> Option<&[u8]> {
    let half = |at: usize| {
        Some(usize::from(u16::from_le_bytes(
            bios.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    let header = half(BIOS_HEADER)?;
    let list = half(header + BIOS_DATA_LIST)?;
    let start = half(list + 4 + 2 * place)?;
    if start == 0 {
        return None;
    }
    bios.get(start..start + half(start)?.max(4))
}

/// What differs between the power processors on boards of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Board {
    /// The work it may do, a bit each.
    allowed: u64,
    /// The message that starts the measuring of the board's voltages, and what goes with it.
    measure: u32,
    /// Where the table with its own part in it says where that starts.
    own_part: usize,
    /// Where the board's values go in its own part, and whether they are in a BIOS table.
    values: Option<usize>,
    /// Whether it gives the table itself.
    has_table: bool,
}

/// The bits with these numbers.
const fn only(bits: &[u32]) -> u64 {
    let mut all = 0;
    let mut at = 0;
    while at < bits.len() {
        all |= 1 << bits[at];
        at += 1;
    }
    all
}

/// What the boards here have in common that no driver wants: the engine's power off, or the
/// whole GPU's, and the power of video blocks that nobody uses.
const RDNA: Board = Board {
    allowed: only(&[
        0, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 15, 16, 22, 23, 24, 25, 26, 29, 31, 32, 33, 36,
        37, 38, 39, 42,
    ]),
    measure: 0x3A,
    own_part: 5,
    values: Some(964),
    has_table: false,
};
const RDNA_2: Board = Board {
    allowed: only(&[
        0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 24, 25, 29, 31, 32, 33,
        37, 38, 39, 42, 44, 45,
    ]),
    measure: 0x36,
    own_part: 5,
    values: Some(1344),
    has_table: false,
};
const RDNA_3: Board = Board {
    allowed: !only(&[19, 20, 23, 31, 46, 48]),
    measure: 0x36,
    own_part: 6,
    values: Some(3484),
    has_table: true,
};
const RDNA_4: Board = Board {
    allowed: !only(&[18, 19, 22, 30, 45, 47]),
    values: None,
    ..RDNA_3
};

fn board(version: (u8, u8, u8)) -> Option<Board> {
    match version {
        (11, 0, 0 | 5 | 9) => Some(RDNA),
        (11, 0, 7 | 11 | 12 | 13) => Some(RDNA_2),
        (13, 0, 0 | 7 | 10) => Some(RDNA_3),
        (14, 0, 2 | 3) => Some(RDNA_4),
        _ => None,
    }
}

/// How far the power processor came.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Clocks follow the load.
    Follows,
    /// It runs by itself, as in a processor, or isn't known: clocks are as the firmware left them.
    LeftAlone,
    /// It didn't take a message.
    Stopped(u32),
}

/// The registers of the mailbox: message, answer and argument.
#[derive(Debug, Clone, Copy)]
struct Mailbox {
    message: Register,
    argument: Register,
    answer: Register,
}

impl Mailbox {
    fn of(version: (u8, u8, u8)) -> Self {
        let (start, segment) = match version {
            (14, 0, 2 | 3) => (0x40, 1),
            _ => (0x240, 0),
        };
        Self {
            message: Register(start + 66, segment),
            argument: Register(start + 82, segment),
            answer: Register(start + 90, segment),
        }
    }

    fn send<R: RegisterIo>(
        self,
        registers: &Registers<R>,
        message: u32,
        argument: u32,
        pause: &mut dyn Pause,
    ) -> Result<(), u32> {
        let block = Block::Power;
        registers.write(block, self.answer, 0);
        registers.write(block, self.argument, argument);
        registers.write(block, self.message, message);
        let is_answered = |word: u32| word != 0;
        match registers.wait(block, self.answer, ANSWER_US, pause, is_answered)
            && registers.read(block, self.answer) == DONE
        {
            true => Ok(()),
            false => Err(message),
        }
    }
}

/// The power processor's own part of the table for a board, with the board's values in it.
fn own_table(board: Board, table: &[u8], bios: &[u8]) -> Option<Vec<u8>> {
    let start = u16::from_le_bytes(
        table
            .get(board.own_part..board.own_part + 2)?
            .try_into()
            .ok()?,
    );
    let mut own = Vec::from(table.get(usize::from(start)..)?);
    if let Some(place) = board.values
        && let Some(values) = bios_table(bios, BIOS_BOARD).and_then(|table| table.get(4..))
        && place < own.len()
    {
        let bytes = values.len().min(own.len() - place);
        own[place..place + bytes].copy_from_slice(&values[..bytes]);
    }
    Some(own)
}

/// Tells the power processor of the board and has it do its work.
pub fn start<R: RegisterIo>(
    registers: &Registers<R>,
    window: Window,
    bios: &[u8],
    file: Option<&Image<'_>>,
    flush: &dyn Fn(),
    pause: &mut dyn Pause,
) -> Outcome {
    let version = registers.blocks.version(Block::Power);
    let mailbox = Mailbox::of(version);
    let mut send = |message, argument| mailbox.send(registers, message, argument, pause);
    let Some(board) = board(version) else {
        let sent = match version {
            (12, 0, _) => send(processor_message::KEEP_ON_RENOIR, 0)
                .and_then(|()| send(processor_message::POWER_UP_RENOIR, 0)),
            (11, 5, _) | (13, 0, 1 | 3) => send(processor_message::KEEP_ON, 0),
            _ => Ok(()),
        };
        return sent.map_or_else(Outcome::Stopped, |()| Outcome::LeftAlone);
    };
    let table = window.address(POWER_TABLE, 0);
    let mut run = || -> Result<(), u32> {
        send(message::TEST, 1)?;
        send(message::TABLE_HIGH, (table >> 32) as u32)?;
        send(message::TABLE_LOW, table as u32)?;
        let whole = if board.has_table {
            window.clear(POWER_TABLE);
            flush();
            send(message::TABLE_FROM_IT, TABLE_ALL)?;
            flush();
            Some(window.copy_out(POWER_TABLE, POWER_TABLE.bytes as usize))
        } else {
            let number = bios_table(bios, BIOS_FIRMWARE)
                .filter(|table| table[3] >= BIOS_TABLE_REVISION)
                .and_then(|table| table.get(BIOS_TABLE_NUMBER..BIOS_TABLE_NUMBER + 4))
                .map_or(0, |word| {
                    u32::from_le_bytes([word[0], word[1], word[2], word[3]])
                });
            match number {
                0 => bios_table(bios, BIOS_POWER).map(Vec::from),
                _ => {
                    file.and_then(|file| Some(Vec::from(&file.bytes()[file.power_table(number)?])))
                }
            }
        };
        let own = whole.and_then(|table| own_table(board, &table, bios));
        let mut own = own.ok_or(message::TABLE_TO_IT)?;
        own.truncate(POWER_TABLE.bytes as usize);
        window.fill(POWER_TABLE, &own);
        flush();
        send(message::TABLE_TO_IT, TABLE_POWER)?;
        send(board.measure, 0)?;
        send(message::ALLOW_HIGH, (board.allowed >> 32) as u32)?;
        send(message::ALLOW_LOW, board.allowed as u32)?;
        send(message::ENABLE_ALL, 0)
    };
    run().map_or_else(Outcome::Stopped, |()| Outcome::Follows)
}

/// Has a processor's power firmware start the graphics engine, where the engine doesn't start
/// with its lists.
pub fn start_engine<R: RegisterIo>(registers: &Registers<R>, pause: &mut dyn Pause) {
    let version = registers.blocks.version(Block::Power);
    if matches!(version, (13, 0, 4 | 11) | (14, 0, 0 | 1 | 4 | 5)) {
        const ENGINE_STAYS_ON: u32 = 0;
        let _ = Mailbox::of(version).send(
            registers,
            processor_message::START_ENGINE,
            ENGINE_STAYS_ON,
            pause,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::registers::Blocks;
    use super::super::window::OWN_BYTES;
    use super::*;
    use crate::gpu::amd_discovery::IpBlock;
    use crate::io::fake::FakeRegs;

    struct NoPause;
    impl Pause for NoPause {
        fn microseconds(&mut self, _: u32) {}
    }

    fn bios() -> Vec<u8> {
        let mut bios = alloc::vec![0; 0x400];
        let mut half = |at: usize, value: u16| {
            bios[at..at + 2].copy_from_slice(&value.to_le_bytes());
        };
        half(BIOS_HEADER, 0x80);
        half(0x80 + BIOS_DATA_LIST, 0xC0);
        half(0xC4 + 2 * BIOS_POWER, 0x100);
        half(0x100, 0x100);
        half(0x105, 0x20);
        half(0xC4 + 2 * BIOS_BOARD, 0x300);
        half(0x300, 8);
        bios[0x120] = 0x55;
        bios[0x304] = 0x77;
        bios
    }

    #[test]
    fn a_board_gets_its_table_with_its_own_values() {
        let bios = bios();
        let small = Board {
            values: Some(16),
            ..RDNA
        };
        let table = bios_table(&bios, BIOS_POWER).unwrap();
        let own = own_table(small, table, &bios).unwrap();
        assert_eq!((own[0], own[16], own.len()), (0x55, 0x77, 0xE0));
        assert_eq!(bios_table(&bios, 9), None);
    }

    #[test]
    fn power_follows_the_load_after_the_board_is_known() {
        let list: Vec<IpBlock> = [11, 34, 40, 41, 255, 1, 108, 42]
            .into_iter()
            .map(|hardware_id| IpBlock {
                hardware_id,
                version: (11, 0, 0),
                base_count: 3,
                ..IpBlock::default()
            })
            .collect();
        let blocks = Blocks::found(&list).unwrap();
        let registers = Registers::new(FakeRegs::default(), 1 << 20, blocks);
        let answer = (0x240 + 90) * 4;
        registers.io.script_reads(answer, &[DONE; 32]);
        let mut memory = alloc::vec![0u64; OWN_BYTES as usize / 8];
        let window = Window {
            pointer: memory.as_mut_ptr().cast(),
            start: 0x100_0000,
            video_start: 0x80_0000_0000,
        };
        let outcome = start(&registers, window, &bios(), None, &|| {}, &mut NoPause);
        assert_eq!(outcome, Outcome::Follows);
        let sent: Vec<u32> = registers
            .io
            .writes()
            .into_iter()
            .filter(|(place, _)| *place == (0x240 + 66) * 4)
            .map(|(_, message)| message)
            .collect();
        assert_eq!(sent, [1, 0xE, 0xF, 0x13, 0x3A, 5, 4, 6]);
        assert_eq!(window.read(POWER_TABLE, 0), 0x55);
    }
}
