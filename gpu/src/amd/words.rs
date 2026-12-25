//! The words that AMD's command processors read: packets, most of which put numbers in
//! registers. A register is named by its place in one of three banks, and those of the drawing
//! state moved with RDNA 4.

use alloc::vec::Vec;
use eggos_shader_compiler::amd::Generation;

const SET_DRAWING: u32 = 0x69;
const SET_SHADER: u32 = 0x76;
const SET_SHARED: u32 = 0x79;
const SET_SHARED_BY_INDEX: u32 = 0x7A;
const COPY_WORD: u32 = 0x40;

/// A register of the drawing state: its place, and that since RDNA 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Drawing(pub u16, pub u16);

impl Drawing {
    /// One that never moved.
    pub(super) const fn same(place: u16) -> Self {
        Self(place, place)
    }

    pub(super) const fn after(self, words: u16) -> Self {
        Self(self.0 + words, self.1 + words)
    }
}

/// The place of the shaders' bank among all registers.
pub(super) const SHADER_BANK: u32 = 0x2C00;

/// A list of words under way.
#[derive(Debug, Clone)]
pub(super) struct Words {
    pub list: Vec<u32>,
    pub generation: Generation,
    /// Whether the queue only computes.
    pub is_compute: bool,
}

pub(super) const fn halves(value: u64) -> [u32; 2] {
    [value as u32, (value >> 32) as u32]
}

impl Words {
    pub(super) const fn new(generation: Generation, is_compute: bool) -> Self {
        Self {
            list: Vec::new(),
            generation,
            is_compute,
        }
    }

    pub(super) fn is_twelve(&self) -> bool {
        self.generation == Generation::Gfx12
    }

    /// A packet whose first word has `flags` in its lowest bits.
    pub(super) fn packet_with(&mut self, operation: u32, flags: u32, words: &[u32]) {
        let count = words.len() as u32 - 1;
        self.list
            .push(3 << 30 | (count & 0x3FFF) << 16 | operation << 8 | flags);
        self.list.extend_from_slice(words);
    }

    pub(super) fn packet(&mut self, operation: u32, words: &[u32]) {
        self.packet_with(operation, 0, words);
    }

    fn set(&mut self, operation: u32, place: u32, values: &[u32]) {
        self.list
            .push(3 << 30 | (values.len() as u32) << 16 | operation << 8);
        self.list.push(place);
        self.list.extend_from_slice(values);
    }

    /// Sets registers of the drawing state from one on.
    pub(super) fn drawing(&mut self, register: Drawing, values: &[u32]) {
        let place = if self.is_twelve() {
            register.1
        } else {
            register.0
        };
        self.set(SET_DRAWING, place.into(), values);
    }

    /// Sets registers of the shaders from one on.
    pub(super) fn shader(&mut self, place: u32, values: &[u32]) {
        self.set(SET_SHADER, place, values);
    }

    /// Sets registers that no state of drawing keeps apart.
    pub(super) fn shared(&mut self, place: u32, values: &[u32]) {
        self.set(SET_SHARED, place, values);
    }

    /// The same for a register that the processor treats in its own way, by a number for that.
    pub(super) fn shared_by_index(&mut self, place: u32, index: u32, value: u32) {
        self.set(SET_SHARED_BY_INDEX, place | index << 28, &[value]);
    }

    /// Has a shader's register take a word from memory.
    pub(super) fn shader_from_memory(&mut self, place: u32, from: u64) {
        const FROM_MEMORY: u32 = 1;
        const WAITS: u32 = 1 << 20;
        let [low, high] = halves(from);
        let register = SHADER_BANK + place;
        self.packet(COPY_WORD, &[FROM_MEMORY | WAITS, low, high, register, 0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_move_with_the_generation() {
        let register = Drawing(0x206, 0x205);
        for (generation, place) in [(Generation::Gfx11, 0x206), (Generation::Gfx12, 0x205)] {
            let mut words = Words::new(generation, false);
            words.drawing(register, &[1, 2]);
            assert_eq!(words.list, [0xC002_6900, place, 1, 2]);
        }
    }

    #[test]
    fn a_shader_s_register_can_come_from_memory() {
        let mut words = Words::new(Generation::Gfx10, true);
        words.shader_from_memory(0x240, 0x12_3456_7890);
        assert_eq!(
            words.list,
            [0xC004_4000, 1 | 1 << 20, 0x3456_7890, 0x12, 0x2E40, 0]
        );
    }
}
