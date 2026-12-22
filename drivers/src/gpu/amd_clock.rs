//! The display and DPP clocks of AMD's DCN 3.x, raised through the GPU's power firmware (SMU)
//! for screens whose pixel clock is above what the firmware lit the first one with (#236). Every
//! output says the pixel clock it needs; the clocks follow the highest, with room for spread
//! spectrum and ramping, and come back down when it goes. The discrete cards take hard minimums
//! through the display mailbox, and DCN 3.0 its own divider after them; the laptops' chips take
//! the clocks through the video BIOS's mailbox, DCN 3.1.5 its message register by an index pair.

use super::amd_atom::MOST_PATHS;
use super::amd_dcn::Generation;
use super::amd_pipe::{DPP_CLOCK_FULL, DPP_CLOCK_RATE, pipes_of};
use super::shared::Shared;
use crate::io::RegisterIo;
use alloc::sync::Arc;

const CARD_MESSAGE: u32 = 0x1628a;
const CARD_ARGUMENT: u32 = 0x16273;
const CARD_ANSWER: u32 = 0x16274;
const CHIP_MESSAGE: u32 = 0x16283;
const CHIP_ARGUMENT: u32 = 0x16293;
const CHIP_ANSWER: u32 = 0x1629b;
const CHIP_315_ARGUMENT: u32 = 0x16265;
const CHIP_315_ANSWER: u32 = 0x16266;
const CHIP_315_INDEX: u32 = 0x0d20;
const CHIP_315_DATA: u32 = 0x0d21;
const CHIP_315_MESSAGE: u32 = 0x03b1_050c;
const REGISTERS_NEEDED: usize = (CHIP_ANSWER as usize + 1) * 4;
const SET_HARD_MINIMUM: u32 = 0x9;
const SET_DISPLAY_CLOCK: u32 = 0x4;
const SET_DPP_CLOCK: u32 = 0x6;
const CARD_30_DISPLAY: u32 = 9;
const CARD_30_DPP: u32 = 10;
const CARD_30_PHY: u32 = 11;
const CARD_32_DISPLAY: u32 = 8;
const CARD_32_DPP: u32 = 9;
const CLOCK_SHIFT: u32 = 16;
const MEGAHERTZ_MASK: u32 = 0xffff;
const ACCEPTED: u32 = 1;
const ANSWER_POLLS: u32 = 50;
const ANSWER_PAUSE_US: u32 = 1000;
const MESSAGE_TRIES: u32 = 5;
const MOST_KHZ: u32 = 1_200_000;
const LEAST_KHZ: u32 = 100_000;
const FASTEST_LINK_MHZ: u32 = 810;
const MARGIN: u32 = 50;
const DIVIDER: u32 = 0x0064;
const DIVIDER_SOURCE_KHZ: u32 = 3_650_000;
const DIVIDER_MASK: u32 = 0x7f;
const DIVIDER_SLOWEST: u32 = 0x7f;
const DISPLAY_CHANGED: u32 = 1 << 19;
const DPP_CHANGED: u32 = 1 << 20;
const DPP_DIVIDER_SHIFT: u32 = 24;

/// The display clocks as the outputs of one card share them.
pub type SharedClock<R> = Arc<Shared<DisplayClock<R>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerFirmware {
    Card { display: u32, dpp: u32 },
    Chip,
    Chip315,
}

impl PowerFirmware {
    fn argument(self) -> u32 {
        match self {
            Self::Card { .. } => CARD_ARGUMENT,
            Self::Chip => CHIP_ARGUMENT,
            Self::Chip315 => CHIP_315_ARGUMENT,
        }
    }

    fn answer(self) -> u32 {
        match self {
            Self::Card { .. } => CARD_ANSWER,
            Self::Chip => CHIP_ANSWER,
            Self::Chip315 => CHIP_315_ANSWER,
        }
    }
}

/// The display clocks of one card and what each of its outputs needs of them.
#[derive(Debug)]
pub struct DisplayClock<R: RegisterIo> {
    regs: R,
    clock_segment: u32,
    pipes: usize,
    firmware: PowerFirmware,
    has_divider: bool,
    floor_khz: u32,
    asked_khz: Option<u32>,
    demands: [u32; MOST_PATHS],
    silent: bool,
}

fn with_margin(pixel_khz: u32) -> u32 {
    pixel_khz.saturating_add(pixel_khz / MARGIN)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Divider {
    code: u32,
    quarters: u32,
}

impl Divider {
    fn for_khz(khz: u32) -> Self {
        let quarters = (4 * DIVIDER_SOURCE_KHZ / khz.max(1)).clamp(8, 248);
        let (first, first_code, step) = match quarters {
            ..64 => (8, 0x08, 1),
            64..128 => (64, 0x40, 2),
            _ => (128, 0x60, 4),
        };
        let steps = (quarters - first) / step;
        Self {
            code: first_code + steps,
            quarters: first + steps * step,
        }
    }

    fn khz(self) -> u32 {
        4 * DIVIDER_SOURCE_KHZ / self.quarters
    }
}

impl<R: RegisterIo> DisplayClock<R> {
    /// The clocks of display block `version` behind `regs`, `bytes` long, whose clock segment is
    /// at dword `clock_segment`; `pixel_khz` is a pixel clock they already carry. `None` where
    /// this driver does not know how to ask for more.
    pub fn new(
        regs: R,
        bytes: usize,
        version: (u8, u8, u8),
        clock_segment: u32,
        pixel_khz: u32,
    ) -> Option<Self> {
        let generation = Generation::of(version).filter(|known| known.runs_firmware())?;
        let firmware = match version {
            (3, 0, 1) => PowerFirmware::Chip,
            (3, 0, _) => PowerFirmware::Card {
                display: CARD_30_DISPLAY,
                dpp: CARD_30_DPP,
            },
            (3, 2, _) => PowerFirmware::Card {
                display: CARD_32_DISPLAY,
                dpp: CARD_32_DPP,
            },
            (3, 1, 5) => PowerFirmware::Chip315,
            _ => PowerFirmware::Chip,
        };
        let is_card = matches!(firmware, PowerFirmware::Card { .. });
        (bytes >= REGISTERS_NEEDED).then_some(Self {
            regs,
            clock_segment,
            pipes: pipes_of(version),
            firmware,
            has_divider: is_card && generation == Generation::Dcn30,
            floor_khz: pixel_khz,
            asked_khz: Some(0),
            demands: [0; MOST_PATHS],
            silent: false,
        })
    }

    /// Notes that the clocks as they are carry `pixel_khz`.
    pub fn already_carries(&mut self, pixel_khz: u32) {
        self.floor_khz = self.floor_khz.max(pixel_khz);
    }

    /// Has the clocks carry `pixel_khz` for output `output` in place of what it needed before;
    /// false, and as they were, when they cannot.
    pub fn carry(&mut self, output: usize, pixel_khz: u32, pause: &mut dyn FnMut(u32)) -> bool {
        let Some(demand) = self.demands.get_mut(output) else {
            return false;
        };
        let before = core::mem::replace(demand, pixel_khz);
        if self.settle(pause) {
            return true;
        }
        self.demands[output] = before;
        let _ = self.settle(pause);
        false
    }

    /// Takes back what output `output` needed.
    pub fn release(&mut self, output: usize, pause: &mut dyn FnMut(u32)) {
        if let Some(demand) = self.demands.get_mut(output) {
            *demand = 0;
            let _ = self.settle(pause);
        }
    }

    fn settle(&mut self, pause: &mut dyn FnMut(u32)) -> bool {
        let most = self.demands.into_iter().max().unwrap_or(0);
        let wanted = match most > self.floor_khz {
            true => with_margin(most),
            false => 0,
        };
        if self.asked_khz == Some(wanted) {
            return true;
        }
        if wanted > MOST_KHZ {
            return false;
        }
        let lowers = self.asked_khz.is_none_or(|asked| wanted < asked);
        let clock_khz = wanted.max(with_margin(self.floor_khz)).max(LEAST_KHZ);
        let reached = self.set_clocks(clock_khz, lowers, pause);
        self.asked_khz = reached.then_some(wanted);
        reached || wanted == 0
    }

    fn set_clocks(&mut self, khz: u32, lowers: bool, pause: &mut dyn FnMut(u32)) -> bool {
        if self.silent || self.has_divider && self.divider() & DIVIDER_MASK == DIVIDER_SLOWEST {
            return false;
        }
        for pipe in 0..self.pipes as u32 {
            self.write(self.clock_segment + DPP_CLOCK_RATE + pipe, DPP_CLOCK_FULL);
        }
        let divider = Divider::for_khz(khz);
        if self.has_divider && lowers && !self.divide(divider, pause) {
            return false;
        }
        let megahertz = match self.has_divider {
            true => divider.khz().div_ceil(1000),
            false => khz.div_ceil(1000),
        };
        let messages = match self.firmware {
            PowerFirmware::Card { display, dpp } => {
                [dpp, display].map(|clock| (SET_HARD_MINIMUM, clock << CLOCK_SHIFT | megahertz))
            }
            _ => [SET_DISPLAY_CLOCK, SET_DPP_CLOCK].map(|message| (message, megahertz)),
        };
        for (message, argument) in messages {
            let granted = self.ask(message, argument, pause);
            if granted.is_none_or(|answer| answer & MEGAHERTZ_MASK < khz / 1000) {
                return false;
            }
        }
        if !self.has_divider {
            return true;
        }
        let link = CARD_30_PHY << CLOCK_SHIFT | FASTEST_LINK_MHZ;
        let _ = self.ask(SET_HARD_MINIMUM, link, pause);
        lowers || self.divide(divider, pause)
    }

    fn read(&self, place: u32) -> u32 {
        self.regs.read32(place as usize * 4)
    }

    fn write(&self, place: u32, value: u32) {
        self.regs.write32(place as usize * 4, value);
    }

    fn answered(&self, pause: &mut dyn FnMut(u32)) -> Option<u32> {
        for _ in 0..ANSWER_POLLS {
            match self.read(self.firmware.answer()) {
                0 => pause(ANSWER_PAUSE_US),
                answer => return Some(answer),
            }
        }
        None
    }

    fn send(&self, message: u32) {
        match self.firmware {
            PowerFirmware::Card { .. } => self.write(CARD_MESSAGE, message),
            PowerFirmware::Chip => self.write(CHIP_MESSAGE, message),
            PowerFirmware::Chip315 => {
                for _ in 0..MESSAGE_TRIES {
                    self.write(CHIP_315_INDEX, CHIP_315_MESSAGE);
                    self.write(CHIP_315_DATA, message);
                    self.write(CHIP_315_INDEX, CHIP_315_MESSAGE);
                    if self.read(CHIP_315_DATA) == message {
                        return;
                    }
                }
            }
        }
    }

    fn ask(&mut self, message: u32, argument: u32, pause: &mut dyn FnMut(u32)) -> Option<u32> {
        let is_card = matches!(self.firmware, PowerFirmware::Card { .. });
        if self.answered(pause).is_none() && !is_card {
            self.silent = true;
            return None;
        }
        self.write(self.firmware.answer(), 0);
        self.write(self.firmware.argument(), argument);
        self.send(message);
        let Some(answer) = self.answered(pause) else {
            self.silent = true;
            return None;
        };
        (answer == ACCEPTED).then(|| self.read(self.firmware.argument()))
    }

    fn divider(&self) -> u32 {
        self.read(self.clock_segment + DIVIDER)
    }

    fn divide(&self, divider: Divider, pause: &mut dyn FnMut(u32)) -> bool {
        let code = divider.code;
        [(0, DISPLAY_CHANGED), (DPP_DIVIDER_SHIFT, DPP_CHANGED)]
            .into_iter()
            .all(|(shift, changed)| {
                let kept = self.divider() & !(DIVIDER_MASK << shift);
                self.write(self.clock_segment + DIVIDER, kept | code << shift);
                (0..ANSWER_POLLS).any(|_| {
                    let took = self.divider() & changed != 0;
                    if !took {
                        pause(ANSWER_PAUSE_US);
                    }
                    took
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    struct Power {
        registers: RefCell<HashMap<usize, u32>>,
        asked: RefCell<Vec<(u32, u32)>>,
        most_mhz: u32,
        answers: bool,
    }

    impl Power {
        fn new(most_mhz: u32, answers: bool) -> Self {
            let ready = [CARD_ANSWER, CHIP_ANSWER].map(|place| (place as usize * 4, ACCEPTED));
            Self {
                registers: RefCell::new(ready.into_iter().collect()),
                asked: RefCell::new(Vec::new()),
                most_mhz,
                answers,
            }
        }

        fn take(&self, message: u32, argument: u32, answer: u32) {
            let mut registers = self.registers.borrow_mut();
            let asked = registers[&(argument as usize * 4)];
            self.asked.borrow_mut().push((message, asked));
            if self.answers {
                let granted = (asked & MEGAHERTZ_MASK).min(self.most_mhz);
                registers.insert(argument as usize * 4, granted);
                registers.insert(answer as usize * 4, ACCEPTED);
            }
        }
    }

    impl RegisterIo for Power {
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
            let value = self.registers.borrow().get(&offset).copied().unwrap_or(0);
            match offset == (0xc0 + DIVIDER) as usize * 4 {
                true => value | DISPLAY_CHANGED | DPP_CHANGED,
                false => value,
            }
        }

        fn write32(&self, offset: usize, value: u32) {
            self.registers.borrow_mut().insert(offset, value);
            if offset == CARD_MESSAGE as usize * 4 {
                self.take(value, CARD_ARGUMENT, CARD_ANSWER);
            }
            if offset == CHIP_MESSAGE as usize * 4 {
                self.take(value, CHIP_ARGUMENT, CHIP_ANSWER);
            }
        }
    }

    fn clock(power: &Power, version: (u8, u8, u8)) -> DisplayClock<&Power> {
        DisplayClock::new(power, 1 << 20, version, 0xc0, 148_500).unwrap()
    }

    #[test]
    fn a_slower_screen_asks_for_nothing_and_a_faster_one_for_its_clock_and_room() {
        let power = Power::new(1200, true);
        let mut clock = clock(&power, (3, 1, 2));
        assert!(clock.carry(0, 148_500, &mut |_| ()));
        assert!(power.asked.borrow().is_empty());
        assert!(clock.carry(1, 594_000, &mut |_| ()));
        assert_eq!(*power.asked.borrow(), [(4, 606), (6, 606)]);
        assert!(clock.carry(0, 533_250, &mut |_| ()));
        assert_eq!(power.asked.borrow().len(), 2);
        clock.release(1, &mut |_| ());
        assert_eq!(power.asked.borrow()[2..], [(4, 544), (6, 544)]);
        clock.release(0, &mut |_| ());
        assert_eq!(power.asked.borrow()[4..], [(4, 152), (6, 152)]);
    }

    #[test]
    fn a_clock_the_card_cannot_reach_is_refused_and_put_back() {
        let power = Power::new(500, true);
        let mut clock = clock(&power, (3, 2, 0));
        assert!(!clock.carry(0, 594_000, &mut |_| ()));
        let asked = power.asked.borrow().clone();
        assert_eq!(asked[0], (9, 9 << 16 | 606));
        assert_eq!(asked[1..], [(9, 9 << 16 | 152), (9, 8 << 16 | 152)]);
        assert!(clock.carry(0, 297_000, &mut |_| ()));
        assert!(!clock.carry(0, 1_188_000, &mut |_| ()));
    }

    #[test]
    fn a_card_that_does_not_answer_is_asked_once() {
        let power = Power::new(1200, false);
        let mut clock = clock(&power, (3, 1, 2));
        assert!(!clock.carry(0, 594_000, &mut |_| ()));
        assert!(!clock.carry(0, 594_000, &mut |_| ()));
        assert_eq!(power.asked.borrow().len(), 1);
        assert!(clock.carry(0, 148_500, &mut |_| ()));
    }

    #[test]
    fn dcn_3_0_divides_its_own_clocks_after_the_card_raised_them() {
        let power = Power::new(1200, true);
        let mut clock = clock(&power, (3, 0, 0));
        assert!(clock.carry(0, 594_000, &mut |_| ()));
        let divider = power.registers.borrow()[&((0xc0 + DIVIDER) as usize * 4)];
        let code = Divider::for_khz(605_880).code;
        assert_eq!(divider & DIVIDER_MASK, code);
        assert_eq!(divider >> DPP_DIVIDER_SHIFT, code);
        assert_eq!(power.asked.borrow()[1], (9, 9 << 16 | 609));
    }

    #[test]
    fn dividers_round_to_the_faster_clock() {
        assert_eq!(Divider::for_khz(1_825_000).code, 0x08);
        assert_eq!(Divider::for_khz(605_880).code, 24);
        assert_eq!(Divider::for_khz(200_000).code, 0x40 + 4);
        assert_eq!(Divider::for_khz(100_000).code, 0x60 + 4);
        for khz in (100_000..=1_200_000).step_by(7_000) {
            assert!(Divider::for_khz(khz).khz() >= khz);
        }
    }

    #[test]
    fn a_register_block_without_the_mailbox_has_no_clock_to_raise() {
        let power = Power::new(1200, true);
        assert!(DisplayClock::new(&power, 0x1000, (3, 1, 2), 0xc0, 0).is_none());
        assert!(DisplayClock::new(&power, 1 << 20, (2, 1, 0), 0xc0, 0).is_none());
    }
}
