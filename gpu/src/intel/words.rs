//! The commands of Intel's engines as words. Those that set the state of drawing have a number
//! in the upper half of their first word; those for the engine itself have one in its top bits.

use eggos_shader_compiler::intel::Generation;

pub(super) use crate::words::halves;
use alloc::vec::Vec;

/// The numbers of the commands for drawing and computing.
pub(super) mod code {
    pub(crate) const VERTEX_FETCH_COUNTS: u32 = 0x680B;
    pub(crate) const PIPELINE_SELECT: u32 = 0x6904;
    pub(crate) const BASE_ADDRESSES: u32 = 0x6101;
    pub(crate) const COMPUTE_MODE: u32 = 0x6105;
    pub(crate) const CLEAR_VALUES: u32 = 0x7804;
    pub(crate) const DEPTH_BUFFER: u32 = 0x7805;
    pub(crate) const STENCIL_BUFFER: u32 = 0x7806;
    pub(crate) const DEPTH_HIERARCHY: u32 = 0x7807;
    pub(crate) const VERTEX_BUFFERS: u32 = 0x7808;
    pub(crate) const VERTEX_ELEMENTS: u32 = 0x7809;
    pub(crate) const INDEX_BUFFER: u32 = 0x780A;
    pub(crate) const VERTEX_FETCH: u32 = 0x780C;
    pub(crate) const MULTISAMPLE: u32 = 0x780D;
    pub(crate) const BLEND_CONSTANT: u32 = 0x780E;
    pub(crate) const SCISSORS: u32 = 0x780F;
    pub(crate) const VERTEX_SHADER: u32 = 0x7810;
    pub(crate) const GEOMETRY_SHADER: u32 = 0x7811;
    pub(crate) const CLIP: u32 = 0x7812;
    pub(crate) const SETUP: u32 = 0x7813;
    pub(crate) const FRAGMENTS: u32 = 0x7814;
    pub(crate) const VERTEX_CONSTANTS: u32 = 0x7815;
    pub(crate) const GEOMETRY_CONSTANTS: u32 = 0x7816;
    pub(crate) const FRAGMENT_CONSTANTS: u32 = 0x7817;
    pub(crate) const SAMPLE_MASK: u32 = 0x7818;
    pub(crate) const HULL_CONSTANTS: u32 = 0x7819;
    pub(crate) const DOMAIN_CONSTANTS: u32 = 0x781A;
    pub(crate) const HULL_SHADER: u32 = 0x781B;
    pub(crate) const TESSELLATION: u32 = 0x781C;
    pub(crate) const DOMAIN_SHADER: u32 = 0x781D;
    pub(crate) const STREAM_OUT: u32 = 0x781E;
    pub(crate) const FRAGMENT_INPUTS: u32 = 0x781F;
    pub(crate) const FRAGMENT_SHADER: u32 = 0x7820;
    pub(crate) const VIEWPORTS: u32 = 0x7821;
    pub(crate) const COARSE_PIXELS: u32 = 0x7822;
    pub(crate) const DEPTH_RANGES: u32 = 0x7823;
    pub(crate) const BLENDING: u32 = 0x7824;
    /// For vertices; those of the four stages that follow come after it.
    pub(crate) const VERTEX_BINDINGS: u32 = 0x7826;
    pub(crate) const FRAGMENT_BINDINGS: u32 = 0x782A;
    /// The same.
    pub(crate) const VERTEX_ROOM: u32 = 0x7830;
    pub(crate) const VERTEX_INSTANCING: u32 = 0x7849;
    pub(crate) const VERTEX_NUMBERS: u32 = 0x784A;
    pub(crate) const TOPOLOGY: u32 = 0x784B;
    pub(crate) const COLOUR_KEY: u32 = 0x784C;
    pub(crate) const FRAGMENT_BLENDING: u32 = 0x784D;
    pub(crate) const DEPTH_STENCIL: u32 = 0x784E;
    pub(crate) const FRAGMENT_EXTRAS: u32 = 0x784F;
    pub(crate) const RASTER: u32 = 0x7850;
    pub(crate) const INPUT_ORDER: u32 = 0x7851;
    pub(crate) const DEPTH_OPERATION: u32 = 0x7852;
    pub(crate) const VERTEX_PACKING: u32 = 0x7855;
    pub(crate) const MORE_VERTEX_NUMBERS: u32 = 0x7856;
    pub(crate) const VERTEX_DISTRIBUTION: u32 = 0x7857;
    /// Since Tiger Lake; the others after it again.
    pub(crate) const VERTEX_ROOM_BY_SLICE: u32 = 0x7858;
    pub(crate) const REPLICATION: u32 = 0x786C;
    pub(crate) const DEPTH_BOUNDS: u32 = 0x7871;
    pub(crate) const MESH_CONTROL: u32 = 0x7877;
    pub(crate) const TASK_CONTROL: u32 = 0x787C;
    pub(crate) const COARSE_PIXEL_SIZE: u32 = 0x7889;
    pub(crate) const DRAWING_RECTANGLE: u32 = 0x7900;
    pub(crate) const LINE_STIPPLE: u32 = 0x7908;
    pub(crate) const SMOOTH_LINES: u32 = 0x790A;
    /// For vertices, then hulls, domains and geometry, then fragments.
    pub(crate) const VERTEX_CONSTANT_ROOM: u32 = 0x7912;
    pub(crate) const BINDING_POOL: u32 = 0x7919;
    pub(crate) const SAMPLE_PLACES: u32 = 0x791C;
    pub(crate) const FLUSH: u32 = 0x7A00;
    pub(crate) const DRAW: u32 = 0x7B00;
    pub(crate) const THREADS: u32 = 0x7000;
    pub(crate) const LOAD_CONSTANTS: u32 = 0x7001;
    pub(crate) const LOAD_DESCRIPTOR: u32 = 0x7002;
    pub(crate) const END_OF_GROUPS: u32 = 0x7004;
    pub(crate) const DISPATCH: u32 = 0x7105;
    pub(crate) const COMPUTE_THREADS: u32 = 0x7200;
    pub(crate) const COMPUTE_DISPATCH: u32 = 0x7208;
}

/// The numbers of the commands for the engine itself.
mod engine {
    pub(super) const END: u32 = 0x0A;
    pub(super) const PREDICATE: u32 = 0x0C;
    pub(super) const MATHS: u32 = 0x1A;
    pub(super) const WAIT: u32 = 0x1C;
    pub(super) const STORE_WORD: u32 = 0x20;
    pub(super) const SET_REGISTER: u32 = 0x22;
    pub(super) const STORE_REGISTER: u32 = 0x24;
    pub(super) const LOAD_REGISTER: u32 = 0x29;
    pub(super) const COPY_WORD: u32 = 0x2E;
}

/// Registers that programs may use.
pub(super) mod register {
    pub(crate) const TIME: u32 = 0x2358;
    pub(crate) const PREDICATE_FIRST: u32 = 0x2400;
    pub(crate) const PREDICATE_SECOND: u32 = 0x2408;
    pub(crate) const FIRST_VERTEX: u32 = 0x2430;
    pub(crate) const VERTICES: u32 = 0x2434;
    pub(crate) const INSTANCES: u32 = 0x2438;
    pub(crate) const FIRST_INSTANCE: u32 = 0x243C;
    pub(crate) const BASE_VERTEX: u32 = 0x2440;
    pub(crate) const GROUPS: u32 = 0x2500;
    /// Sixteen of 64 bits.
    pub(crate) const NUMBERS: u32 = 0x2600;
    pub(crate) const CONSTANTS_MODE: u32 = 0x20D8;
    pub(crate) const CACHE_MODE: u32 = 0x7004;
    pub(crate) const SLICE_MODE: u32 = 0x7014;
    pub(crate) const CACHE_SHARES: u32 = 0x7034;
    pub(crate) const CACHE_SHARES_TWELVE: u32 = 0xB134;
    pub(crate) const SAMPLER_MODE: u32 = 0xE18C;
    pub(crate) const TEXEL_OFFSET_MODE: u32 = 0xE194;
}

/// What is written back, thrown away or waited for. The lower half is the second word of the
/// command, the upper half what goes in its first.
pub(super) mod flush {
    pub(crate) const DEPTH: u64 = 1;
    pub(crate) const FRAGMENTS_DONE: u64 = 1 << 1;
    pub(crate) const STATES: u64 = 1 << 2;
    pub(crate) const CONSTANTS: u64 = 1 << 3;
    pub(crate) const VERTICES: u64 = 1 << 4;
    /// What shaders wrote, as far as the memory.
    pub(crate) const FAR_DATA: u64 = 1 << 5;
    pub(crate) const IMAGES: u64 = 1 << 10;
    pub(crate) const CODE: u64 = 1 << 11;
    pub(crate) const TARGETS: u64 = 1 << 12;
    pub(crate) const DEPTH_WAITS: u64 = 1 << 13;
    pub(crate) const ENGINE_WAITS: u64 = 1 << 20;
    pub(crate) const TILES: u64 = 1 << 28;
    /// What shaders wrote, as far as the cache that all share.
    pub(crate) const NEAR_DATA: u64 = 1 << (32 + 9);
    pub(crate) const READ_ONLY: u64 = 1 << (32 + 10);
    pub(crate) const PLAIN_DATA: u64 = 1 << (32 + 11);
    /// What the engine that only computes, or one that computes for now, doesn't have.
    pub(super) const DRAWS: u64 = DEPTH | FRAGMENTS_DONE | VERTICES | TARGETS | DEPTH_WAITS | TILES;
}

/// What a flush writes once it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum After {
    /// 64 bits.
    Number(u64),
    PassedSamples,
    Time,
}

/// Sums on the engine's own numbers of 64 bits.
pub(super) mod maths {
    const LOAD: u32 = 0x080 << 20;
    const STORE: u32 = 0x180 << 20;
    const STORE_INVERTED: u32 = 0x580 << 20;
    const FIRST: u32 = 0x20 << 10;
    const SECOND: u32 = 0x21 << 10;
    const SUM: u32 = 0x31;
    const IS_ZERO: u32 = 0x32;
    const ADD: u32 = 0x100 << 20;
    const SUBTRACT: u32 = 0x101 << 20;
    const AND: u32 = 0x102 << 20;

    /// Number `to` becomes `from` less `by`.
    pub(crate) const fn difference(to: u32, from: u32, by: u32) -> [u32; 4] {
        [
            LOAD | FIRST | from,
            LOAD | SECOND | by,
            SUBTRACT,
            STORE | to << 10 | SUM,
        ]
    }

    /// Number `to` becomes the bits that `a` and `b` both have.
    pub(crate) const fn both(to: u32, a: u32, b: u32) -> [u32; 4] {
        [
            LOAD | FIRST | a,
            LOAD | SECOND | b,
            AND,
            STORE | to << 10 | SUM,
        ]
    }

    /// Number `to` becomes all ones where `from` isn't zero, else zero; `zero` is a zero.
    pub(crate) const fn is_there(to: u32, from: u32, zero: u32) -> [u32; 4] {
        [
            LOAD | FIRST | from,
            LOAD | SECOND | zero,
            ADD,
            STORE_INVERTED | to << 10 | IS_ZERO,
        ]
    }
}

/// How the engine's predicate is made of its two numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Predicate {
    Equal,
    Different,
    /// True where the last wasn't and the numbers are equal, or the other way round.
    ChangesWhereEqual,
}

#[derive(Debug)]
pub(super) struct Words {
    pub list: Vec<u32>,
    pub generation: Generation,
    /// Whether the engine can't draw, or computes for now.
    pub only_computes: bool,
    /// Eight bytes that anything may be written to.
    pub spare: u64,
}

impl Words {
    pub(super) const fn new(generation: Generation) -> Self {
        Self {
            list: Vec::new(),
            generation,
            only_computes: false,
            spare: 0,
        }
    }

    pub(super) fn command(&mut self, code: u32, body: &[u32]) {
        self.command_with(code, 0, body);
    }

    /// The same with more bits in the first word.
    pub(super) fn command_with(&mut self, code: u32, flags: u32, body: &[u32]) {
        let length = (body.len() as u32).saturating_sub(1);
        self.list.push(code << 16 | flags | length);
        self.list.extend_from_slice(body);
    }

    fn engine(&mut self, operation: u32, flags: u32, body: &[u32]) {
        let length = (body.len() as u32).saturating_sub(1);
        self.list.push(operation << 23 | flags | length);
        self.list.extend_from_slice(body);
    }

    /// A register as commands name it: since Ice Lake those of each engine from its own start.
    fn own_register(&self, register: u32) -> (u32, u32) {
        const FROM_ENGINE: u32 = 1 << 19;
        const ENGINE: core::ops::Range<u32> = 0x2000..0x4000;
        match self.generation >= Generation::Gfx11 && ENGINE.contains(&register) {
            true => (register - ENGINE.start, FROM_ENGINE),
            false => (register, 0),
        }
    }

    pub(super) fn set_register(&mut self, register: u32, value: u32) {
        let (register, flags) = self.own_register(register);
        self.engine(engine::SET_REGISTER, flags, &[register, value]);
    }

    /// Sets bits of a register whose upper half says which bits are meant.
    pub(super) fn set_bits(&mut self, register: u32, bits: u32) {
        self.set_register(register, bits << 16 | bits);
    }

    pub(super) fn load_register(&mut self, register: u32, from: u64) {
        let (register, flags) = self.own_register(register);
        let [low, high] = halves(from);
        self.engine(engine::LOAD_REGISTER, flags, &[register, low, high]);
    }

    pub(super) fn store_register(&mut self, register: u32, to: u64) {
        self.store_register_with(register, to, 0);
    }

    /// Stores it only where the predicate is true.
    pub(super) fn store_register_if(&mut self, register: u32, to: u64) {
        const BY_PREDICATE: u32 = 1 << 21;
        self.store_register_with(register, to, BY_PREDICATE);
    }

    fn store_register_with(&mut self, register: u32, to: u64, more: u32) {
        let (register, flags) = self.own_register(register);
        let [low, high] = halves(to);
        self.engine(engine::STORE_REGISTER, flags | more, &[register, low, high]);
    }

    /// One of the engine's numbers of 64 bits, from memory and back.
    pub(super) fn load_number(&mut self, number: u32, from: u64) {
        let register = register::NUMBERS + number * 8;
        self.load_register(register, from);
        self.load_register(register + 4, from + 4);
    }

    pub(super) fn set_number(&mut self, number: u32, value: u64) {
        let register = register::NUMBERS + number * 8;
        let [low, high] = halves(value);
        self.set_register(register, low);
        self.set_register(register + 4, high);
    }

    pub(super) fn store_number(&mut self, number: u32, to: u64) {
        let register = register::NUMBERS + number * 8;
        self.store_register(register, to);
        self.store_register(register + 4, to + 4);
    }

    pub(super) fn compute(&mut self, steps: &[u32]) {
        self.engine(engine::MATHS, 0, steps);
    }

    pub(super) fn store_word(&mut self, to: u64, word: u32) {
        let [low, high] = halves(to);
        self.engine(engine::STORE_WORD, 0, &[low, high, word]);
    }

    pub(super) fn copy_word(&mut self, from: u64, to: u64) {
        let ([from_low, from_high], [low, high]) = (halves(from), halves(to));
        self.engine(engine::COPY_WORD, 0, &[low, high, from_low, from_high]);
    }

    /// Has the engine go on only when a word in memory is `word`.
    pub(super) fn wait(&mut self, at: u64, word: u32) {
        const LOOKS_AGAIN: u32 = 1 << 15;
        const EQUAL: u32 = 4 << 12;
        let [low, high] = halves(at);
        let mut body = alloc::vec![word, low, high];
        if self.generation >= Generation::Xe2 {
            body.push(0);
        }
        self.engine(engine::WAIT, LOOKS_AGAIN | EQUAL, &body);
    }

    pub(super) fn predicate(&mut self, predicate: Predicate) {
        const EQUAL: u32 = 2;
        const CHANGE: u32 = 3 << 3;
        const LOAD: u32 = 2 << 6;
        const LOAD_INVERTED: u32 = 3 << 6;
        let how = match predicate {
            Predicate::Equal => LOAD,
            Predicate::Different => LOAD_INVERTED,
            Predicate::ChangesWhereEqual => LOAD | CHANGE,
        };
        self.list.push(engine::PREDICATE << 23 | how | EQUAL);
    }

    /// What of `wanted` this engine has, with what each needs beside it.
    fn known(&self, wanted: u64) -> u64 {
        use Generation::{Gfx11, Gfx12, Gfx12Half, Xe2};
        let generation = self.generation;
        let mut own = wanted;
        if generation < Gfx12 {
            if own & (flush::NEAR_DATA | flush::PLAIN_DATA) != 0 {
                own |= flush::FAR_DATA;
            }
            own &= !(flush::NEAR_DATA | flush::READ_ONLY);
        }
        if generation < Gfx12Half {
            own &= !flush::PLAIN_DATA;
        }
        if !matches!(generation, Gfx12 | Gfx12Half) {
            own &= !flush::TILES;
        }
        if generation >= Xe2 {
            own &= !flush::FAR_DATA;
        }
        if own & flush::DEPTH != 0 && generation >= Gfx12 {
            own |= flush::DEPTH_WAITS;
        }
        if self.only_computes {
            own &= !flush::DRAWS;
        }
        let company = flush::DEPTH
            | flush::FRAGMENTS_DONE
            | flush::FAR_DATA
            | flush::TARGETS
            | flush::DEPTH_WAITS;
        let is_lonely = own & flush::ENGINE_WAITS != 0 && own & company == 0;
        if is_lonely && generation <= Gfx11 {
            own |= match self.only_computes {
                true => flush::FAR_DATA,
                false => flush::FRAGMENTS_DONE,
            };
        }
        own
    }

    fn write_flush(&mut self, own: u64, after: Option<(After, u64)>) {
        let [bits, first] = halves(own);
        let (how, to, number) = match after {
            None => (0, 0, 0),
            Some((After::Number(number), to)) => (1, to, number),
            Some((After::PassedSamples, to)) => (2, to, 0),
            Some((After::Time, to)) => (3, to, 0),
        };
        let [low, high] = halves(to);
        let [number_low, number_high] = halves(number);
        let body = [bits | how << 14, low, high, number_low, number_high];
        self.command_with(code::FLUSH, first, &body);
    }

    pub(super) fn flush(&mut self, wanted: u64) {
        self.flush_then(wanted, None);
    }

    pub(super) fn flush_then(&mut self, wanted: u64, after: Option<(After, u64)>) {
        let own = self.known(wanted);
        if own == 0 && after.is_none() {
            return;
        }
        let is_nine = self.generation < Generation::Gfx11;
        if is_nine && own & flush::VERTICES != 0 {
            self.write_flush(0, None);
        }
        self.write_flush(own, after);
    }

    /// Flushes, and has the engine wait until all of it is written.
    pub(super) fn finish(&mut self, wanted: u64) {
        let spare = self.spare;
        let wanted = wanted | flush::ENGINE_WAITS;
        self.flush_then(wanted, Some((After::Number(0), spare)));
    }

    /// Ends the list, at a multiple of eight bytes.
    pub(super) fn end(&mut self) {
        self.list.push(engine::END << 23);
        if !self.list.len().is_multiple_of(2) {
            self.list.push(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_of_an_engine_are_named_from_its_start() {
        let mut words = Words::new(Generation::Gfx9);
        words.set_register(register::GROUPS, 5);
        words.set_register(register::CACHE_MODE, 6);
        assert_eq!(words.list, [0x1100_0001, 0x2500, 5, 0x1100_0001, 0x7004, 6]);
        let mut words = Words::new(Generation::Gfx12);
        words.set_register(register::GROUPS, 5);
        assert_eq!(words.list, [0x1108_0001, 0x500, 5]);
    }

    #[test]
    fn flushes_have_only_what_the_generation_knows() {
        let wanted = flush::NEAR_DATA | flush::TILES | flush::PLAIN_DATA;
        let of = |generation, only_computes| {
            let mut words = Words::new(generation);
            words.only_computes = only_computes;
            words.flush(wanted);
            words.list[..2].to_vec()
        };
        assert_eq!(of(Generation::Gfx9, false), [0x7A00_0004, 1 << 5]);
        assert_eq!(of(Generation::Gfx12, false), [0x7A00_0204, 1 << 28]);
        assert_eq!(of(Generation::Gfx12Half, true), [0x7A00_0A04, 0]);
        assert_eq!(of(Generation::Xe2, false), [0x7A00_0A04, 0]);
    }

    #[test]
    fn a_wait_alone_gets_company_before_tiger_lake() {
        let mut words = Words::new(Generation::Gfx11);
        words.flush(flush::ENGINE_WAITS);
        assert_eq!(words.list[1], 1 << 20 | 1 << 1);
        words.only_computes = true;
        words.flush(flush::ENGINE_WAITS);
        assert_eq!(words.list[7], 1 << 20 | 1 << 5);
    }
}
