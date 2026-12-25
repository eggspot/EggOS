//! The engines, and the lists of contexts that they work through. The driver gives an engine
//! one or two contexts; it runs the first until its ring ends and then the second, and says of
//! each when it has left it. A new list takes the place of the old one.

use super::chips::Chip;
use super::registers::Registers;
use crate::gpu::render::Pause;
use crate::io::RegisterIo;
use alloc::vec::Vec;

/// What an engine does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    /// Everything.
    Drawing,
    /// Compute shaders.
    Compute,
    /// Copies and fills.
    Copy,
}

/// Where the registers of an engine start.
pub const fn base(kind: EngineKind) -> usize {
    match kind {
        EngineKind::Drawing => 0x2000,
        EngineKind::Compute => 0x1_A000,
        EngineKind::Copy => 0x2_2000,
    }
}

const STATUS_PAGE: usize = 0x80;
const READS_BEYOND: usize = 0x94;
const STATUS_WRITES: usize = 0x98;
const RING_MODE: usize = 0x9C;
const INTERRUPT_MASK: usize = 0xA8;
const RESET: usize = 0xD0;
const LIST_OLD: usize = 0x230;
const MODE: usize = 0x29C;
const EVENTS: usize = 0x370;
const EVENT_PLACES: usize = 0x3A0;
const MORE_EVENTS: usize = 0x3C0;
const OPEN_REGISTERS: usize = 0x4D0;
const LIST: usize = 0x510;
const LIST_CONTROL: usize = 0x550;
const COMMAND_KINDS: usize = 0xC4;
const COMPUTE_MODE: usize = 0x1_4800;
const COMPUTE_SHARES: usize = 0x1_4804;
const DOMAINS: usize = 0x941C;

const STOPS: u32 = 1 << 8;
const HAS_STOPPED: u32 = 1 << 9;
const KEEPS_NO_NESTED: u32 = 1 << 12;
const OPEN_COUNT: usize = 12;
const EVENTS_IN_FIRST: u32 = 6;

/// What the engine can interrupt for: a program's mark, a mistake in the commands and a change
/// of contexts.
pub const CAUSES: u32 = 1 | 1 << 3 | 1 << 8;

/// An engine and the contexts that it has, by their numbers.
#[derive(Debug)]
pub struct Engine {
    pub kind: EngineKind,
    chip: Chip,
    /// What it works through now, and what is to take its place.
    pub loaded: Vec<u32>,
    pub asked: Option<Vec<u32>>,
    events_read: u32,
}

impl Engine {
    pub fn new(chip: Chip, kind: EngineKind) -> Self {
        Self {
            kind,
            chip,
            loaded: Vec::new(),
            asked: None,
            events_read: 0,
        }
    }

    fn event_places(&self) -> u32 {
        if self.chip.version < 1100 { 6 } else { 12 }
    }

    pub fn has(&self, context: u32) -> bool {
        let asked = self.asked.iter().flatten();
        self.loaded.iter().chain(asked).any(|&own| own == context)
    }

    /// Makes the engine take lists. `status` is a page in the driver's table, `open` are the
    /// registers that programs' commands may reach.
    pub fn start<R: RegisterIo>(
        &mut self,
        registers: &Registers<R>,
        status: u32,
        open: &[u32],
        shares: u32,
    ) {
        const TAKES_LISTS_OLD: u32 = 1 << 15;
        const TAKES_LISTS: u32 = 1 << 3;
        let first = base(self.kind);
        let version = self.chip.version;
        if self.kind == EngineKind::Compute {
            registers.switch_on(COMPUTE_MODE, 1);
            if version < 1270 {
                registers.write(COMPUTE_SHARES, shares);
            }
        }
        registers.write(first + STATUS_WRITES, !0);
        registers.write(first + INTERRUPT_MASK, !CAUSES);
        registers.write(first + STATUS_PAGE, status);
        registers.switch_on(
            first + MODE,
            match version {
                ..1100 => TAKES_LISTS_OLD,
                _ => TAKES_LISTS,
            },
        );
        registers.switch_off(first + RING_MODE, STOPS);
        if version >= 1255 {
            registers.switch_off(first + RING_MODE, KEEPS_NO_NESTED);
        }
        if version >= 1200 {
            const KINDS: u32 = 0x3F7E;
            let kind = super::memory::kind_for_copies(&self.chip);
            let word = kind << 8 | kind << 1;
            registers.write(first + COMMAND_KINDS, KINDS << 16 | word);
        }
        let own: &[u32] = match self.kind {
            EngineKind::Drawing => open,
            _ => &[],
        };
        for place in 0..OPEN_COUNT {
            let nothing = (first + READS_BEYOND) as u32;
            let register = own.get(place).copied().unwrap_or(nothing);
            registers.write(first + OPEN_REGISTERS + 4 * place, register);
        }
        let last = self.event_places() - 1;
        registers.write(first + EVENT_PLACES, 0xFFFF << 16 | last << 8 | last);
        registers.read(first + EVENT_PLACES);
        self.events_read = last;
        self.loaded.clear();
        self.asked = None;
    }

    /// Gives the engine a list: the contexts' numbers and the words that name them.
    pub fn load<R: RegisterIo>(&mut self, registers: &Registers<R>, list: &[(u32, u64)]) {
        let first = base(self.kind);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        let word = |place: usize| list.get(place).map_or(0, |(_, word)| *word);
        if self.chip.version < 1100 {
            for place in [1, 0] {
                registers.write(first + LIST_OLD, (word(place) >> 32) as u32);
                registers.write(first + LIST_OLD, word(place) as u32);
            }
        } else {
            for place in 0..2 {
                registers.write(first + LIST + 8 * place, word(place) as u32);
                registers.write(first + LIST + 8 * place + 4, (word(place) >> 32) as u32);
            }
            registers.write(first + LIST_CONTROL, 1);
        }
        self.asked = Some(list.iter().map(|(number, _)| *number).collect());
    }

    /// Whether an event says that the engine has begun with a new list, rather than that it has
    /// left a context.
    fn is_new_list(&self, low: u32, high: u32) -> bool {
        const FROM_IDLE_OR_PREEMPTED: u32 = 0b11;
        match self.chip.version {
            ..1200 => low & FROM_IDLE_OR_PREEMPTED != 0,
            ..1255 => {
                let is_none = |word: u32| word >> 15 & 0x7FF == 0x7FF;
                is_none(high) || low & 1 != 0
            }
            _ => {
                let is_none = |word: u32| word >> 10 & 0xFFFF == 0xFFFF;
                is_none(high) || high & 1 << 1 != 0
            }
        }
    }

    /// Reads what the engine has said since the last time.
    pub fn take_events<R: RegisterIo>(&mut self, registers: &Registers<R>) {
        let first = base(self.kind);
        let mask = if self.chip.version < 1100 { 7 } else { 0xF };
        let written = registers.read(first + EVENT_PLACES) & mask;
        if written >= self.event_places() {
            return;
        }
        while self.events_read != written {
            self.events_read = (self.events_read + 1) % self.event_places();
            let place = match self.events_read {
                place @ ..EVENTS_IN_FIRST => EVENTS + 8 * place as usize,
                place => MORE_EVENTS + 8 * (place - EVENTS_IN_FIRST) as usize,
            };
            let low = registers.read(first + place);
            let high = registers.read(first + place + 4);
            if self.is_new_list(low, high) {
                if let Some(asked) = self.asked.take() {
                    self.loaded = asked;
                }
            } else if !self.loaded.is_empty() {
                self.loaded.remove(0);
            }
        }
    }

    /// The bit of the engine's part of the GPU for resets.
    fn domain(&self) -> u32 {
        match (self.kind, self.chip.version) {
            (EngineKind::Copy, ..1100) => 1 << 3,
            (EngineKind::Copy, _) => 1 << 2,
            _ => 1 << 1,
        }
    }

    /// Whether a reset of this engine takes that one's work too.
    pub fn is_reset_with(&self, other: &Self) -> bool {
        self.domain() == other.domain()
    }

    fn prepare_reset<R: RegisterIo>(&self, registers: &Registers<R>, pause: &mut dyn Pause) {
        const ASKS: u32 = 1;
        const IS_READY: u32 = 1 << 1;
        const HAS_FAILED: u32 = 1 << 2;
        const STOP_US: u32 = 1000;
        const READY_US: u32 = 700;
        let first = base(self.kind);
        registers.switch_on(first + RING_MODE, STOPS);
        registers.wait(first + RING_MODE, STOP_US, pause, |word| {
            word & HAS_STOPPED != 0
        });
        let state = registers.read(first + RESET);
        if state & HAS_FAILED != 0 {
            registers.switch_on(first + RESET, HAS_FAILED);
            registers.wait(first + RESET, READY_US, pause, |word| {
                word & HAS_FAILED == 0
            });
        } else if state & IS_READY == 0 {
            registers.switch_on(first + RESET, ASKS);
            registers.wait(first + RESET, READY_US, pause, |word| word & IS_READY != 0);
        }
    }

    fn finish_reset<R: RegisterIo>(&self, registers: &Registers<R>) {
        registers.switch_off(base(self.kind) + RESET, 1);
    }
}

/// Resets parts of the GPU by their bits; whether it did.
fn reset_domains<R: RegisterIo>(
    registers: &Registers<R>,
    chip: &Chip,
    domains: u32,
    pause: &mut dyn Pause,
) -> bool {
    const RESET_US: u32 = 5000;
    const SETTLE_US: u32 = 50;
    let times = if chip.version < 1270 { 2 } else { 1 };
    let mut is_done = true;
    for _ in 0..times {
        registers.write(DOMAINS, domains);
        is_done &= registers.wait(DOMAINS, RESET_US, pause, |word| word & domains == 0);
    }
    pause.microseconds(SETTLE_US);
    is_done
}

/// Resets engines that are reset together, whatever they do; whether it did.
pub fn reset<R: RegisterIo>(
    registers: &Registers<R>,
    chip: &Chip,
    engines: &[&Engine],
    pause: &mut dyn Pause,
) -> bool {
    let mut domains = 0;
    for engine in engines {
        engine.prepare_reset(registers, pause);
        domains |= engine.domain();
    }
    let is_done = reset_domains(registers, chip, domains, pause);
    for engine in engines {
        engine.finish_reset(registers);
    }
    is_done
}

/// Resets everything but the screens; whether it did.
pub fn reset_whole<R: RegisterIo>(
    registers: &Registers<R>,
    chip: &Chip,
    engines: &[Engine],
    pause: &mut dyn Pause,
) -> bool {
    const ALL: u32 = 1;
    for engine in engines {
        engine.prepare_reset(registers, pause);
    }
    let is_done = reset_domains(registers, chip, ALL, pause);
    for engine in engines {
        engine.finish_reset(registers);
    }
    is_done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_say_what_became_of_the_lists() {
        let engine = |device| Engine::new(Chip::of(device).unwrap(), EngineKind::Drawing);
        let nine = engine(0x1912);
        assert!(nine.is_new_list(1, 0));
        assert!(nine.is_new_list(1 << 15 | 2, 0));
        assert!(!nine.is_new_list(1 << 4 | 1 << 3, 0));
        let twelve = engine(0x9A49);
        let none = 0x7FF << 15;
        assert!(twelve.is_new_list(5 << 15, none));
        assert!(twelve.is_new_list(5 << 15 | 1, 6 << 15));
        assert!(!twelve.is_new_list(none, 5 << 15));
        let alchemist = engine(0x56A0);
        let none = 0xFFFF << 10;
        assert!(alchemist.is_new_list(5 << 10, none));
        assert!(alchemist.is_new_list(5 << 10, 6 << 10 | 2));
        assert!(!alchemist.is_new_list(none, 5 << 10));
    }
}
