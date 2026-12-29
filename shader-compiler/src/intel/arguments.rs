//! What the hardware puts in registers before a shader starts, and where.

use super::Shape;
use super::{CompileError, Generation};
use crate::ir::Stage;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

/// A word the hardware or the driver gives: one for all lanes, or one for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Argument(pub u32);

impl Argument {
    /// The words of the thread's header.
    const HEADER: u32 = 0x400;
    const BY_LANE: u32 = 0x800;
    const ATTRIBUTE: u32 = 0x800;
    pub(super) const VERTEX: Self = Self(0xC00);
    pub(super) const INSTANCE: Self = Self(0xC01);
    pub(super) const DEPTH: Self = Self(0xD00);
    pub(super) const W: Self = Self(0xD01);
    pub(super) const COVERAGE: Self = Self(0xD02);
    const WEIGHT: u32 = 0xE00;
    /// The subgroup's number in its workgroup, where the driver gives one to each thread.
    pub(super) const SUBGROUP: Self = Self(0x500);

    /// The word of [`super::UserData`] at `index`.
    pub(super) const fn user(index: u32) -> Self {
        Self(index)
    }

    pub(super) const fn header(word: u32) -> Self {
        Self(Self::HEADER + word)
    }

    /// A component of the vertex attribute at `place`.
    pub(super) const fn attribute(place: u32, component: u8) -> Self {
        Self(Self::ATTRIBUTE + place * 4 + component as u32)
    }

    /// The weight of the second or third vertex; the ways are numbered as the hardware has
    /// them, the three with perspective first.
    pub(super) const fn weight(way: u32, component: u32) -> Self {
        Self(Self::WEIGHT + way * 2 + component)
    }

    pub(super) const fn is_attribute(self) -> bool {
        self.0 >= Self::ATTRIBUTE && self.0 < Self::VERTEX.0
    }

    pub(super) const fn is_shared(self) -> bool {
        self.0 < Self::BY_LANE
    }
}

/// Where in the registers a shader starts with, laid out one after another, a word is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Position {
    Byte(u32),
    /// The registers with each lane's word: one, or one for each eight lanes.
    Row([u16; 2]),
}

/// The registers a shader starts with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Layout {
    pub places: BTreeMap<Argument, Position>,
    /// The first register the driver's words are in.
    pub first_words: u16,
    /// The first register after what the hardware gives, where a fragment shader's inputs are.
    pub first_inputs: u16,
    /// How many registers there are before the shader's own.
    pub registers: u16,
    /// The ways of interpolating that weights are given for, a bit each.
    pub ways: u8,
    pub has_depth: bool,
    pub has_w: bool,
    pub has_coverage: bool,
    /// The components of each vertex attribute, a bit each.
    pub components: Vec<u8>,
    pub has_vertex_number: bool,
    pub has_instance_number: bool,
    /// Whether the driver's words are in memory, at the address given in their place.
    pub is_in_memory: bool,
    /// Whether the shader fetches its attributes from where the hardware put them.
    pub is_pulled: bool,
    pub has_thread_number: bool,
}

/// What decides the layout besides the words used.
#[derive(Debug, Clone, Copy)]
pub(super) struct Stated {
    pub stage: Stage,
    pub shape: Shape,
    pub user_words: u32,
    /// Whether the driver may only know some of its words when the shader starts.
    pub has_late_words: bool,
    /// How many vertex attributes, or inputs of a fragment, there are.
    pub inputs: u16,
}

const WAYS: u32 = 6;
/// The registers vertex attributes may start in.
const MOST_ATTRIBUTE_REGISTERS: u16 = 64;
/// Registers left to a shader whatever it starts with.
const LEFT_FREE: u16 = 24;

struct Laying<'a> {
    shape: Shape,
    used: &'a BTreeSet<Argument>,
    layout: Layout,
    next: u16,
}

impl Laying<'_> {
    fn has(&self, argument: Argument) -> bool {
        self.used.contains(&argument)
    }

    fn put(&mut self, argument: Argument, position: Position) {
        if self.has(argument) {
            self.layout.places.insert(argument, position);
        }
    }

    /// Gives `argument` the next row.
    fn row(&mut self, argument: Argument) {
        let row = u16::from(self.shape.row());
        self.put(argument, Position::Row([self.next, self.next + row - 1]));
        self.next += row;
    }

    /// Puts the driver's words from the next register on.
    fn words(&mut self, count: u32) {
        let size = u32::from(self.shape.generation.register_bytes());
        let first = u32::from(self.next) * size;
        self.layout.first_words = self.next;
        for index in 0..count {
            self.put(Argument::user(index), Position::Byte(first + index * 4));
        }
        self.next += (count * 4).div_ceil(size) as u16;
    }

    fn fragment(&mut self, stated: Stated) {
        let row = u16::from(self.shape.row());
        self.next = match self.shape.generation >= Generation::Xe2 {
            true => 1,
            false => 2,
        };
        for way in 0..WAYS {
            let [across, down] = [0, 1].map(|component| Argument::weight(way, component));
            if !self.has(across) && !self.has(down) {
                continue;
            }
            self.layout.ways |= 1 << way;
            let halves = |first: u16| Position::Row([first, first + 2 * (row - 1)]);
            self.put(across, halves(self.next));
            self.put(down, halves(self.next + 1));
            self.next += 2 * row;
        }
        for argument in [Argument::DEPTH, Argument::W, Argument::COVERAGE] {
            if self.has(argument) {
                self.row(argument);
            }
        }
        self.layout.has_depth = self.has(Argument::DEPTH);
        self.layout.has_w = self.has(Argument::W);
        self.layout.has_coverage = self.has(Argument::COVERAGE);
        self.words(stated.user_words);
        self.layout.first_inputs = self.next;
        let count = stated.inputs;
        self.next += match self.shape.generation >= Generation::Xe2 {
            true => (count * 4).div_ceil(5),
            false => count * 2,
        };
    }

    fn vertex(&mut self, stated: Stated) {
        self.next = 2;
        self.words(stated.user_words);
        self.layout.first_inputs = self.next;
        let rows = self.used.iter().filter(|argument| argument.is_attribute());
        let filled = rows.count() as u16 * u16::from(self.shape.row());
        self.layout.is_pulled = filled > MOST_ATTRIBUTE_REGISTERS;
        let given = match self.layout.is_pulled {
            true => 0,
            false => stated.inputs,
        };
        for place in 0..given {
            let mut components = 0;
            for component in 0..4 {
                let argument = Argument::attribute(place.into(), component);
                if self.has(argument) {
                    components |= 1 << component;
                    self.row(argument);
                }
            }
            self.layout.components.push(components);
        }
        self.layout.has_vertex_number = self.has(Argument::VERTEX);
        self.layout.has_instance_number = self.has(Argument::INSTANCE);
        for argument in [Argument::VERTEX, Argument::INSTANCE] {
            if self.has(argument) {
                self.row(argument);
            }
        }
    }

    fn compute(&mut self, stated: Stated) {
        const INLINE_BYTES: u32 = 32;
        self.next = 1;
        let generation = self.shape.generation;
        let size = u32::from(generation.register_bytes());
        if generation >= Generation::Gfx12Half {
            self.layout.first_words = 1;
            self.layout.is_in_memory =
                stated.has_late_words || stated.user_words * 4 > INLINE_BYTES;
            if !self.layout.is_in_memory {
                self.words(stated.user_words);
            }
            self.next = 2;
            return;
        }
        self.words(stated.user_words);
        self.layout.has_thread_number = true;
        self.put(
            Argument::SUBGROUP,
            Position::Byte(u32::from(self.next) * size),
        );
        self.next += 1;
    }
}

/// Lays out the words in `used`.
///
/// # Errors
/// When there are more than fit.
pub(super) fn lay_out(stated: Stated, used: &BTreeSet<Argument>) -> Result<Layout, CompileError> {
    let mut laying = Laying {
        shape: stated.shape,
        used,
        layout: Layout::default(),
        next: 0,
    };
    for word in 0..16 {
        laying.put(Argument::header(word), Position::Byte(word * 4));
    }
    match stated.stage {
        Stage::Fragment => laying.fragment(stated),
        Stage::Vertex => laying.vertex(stated),
        _ => laying.compute(stated),
    }
    laying.layout.registers = laying.next;
    match laying.next + LEFT_FREE > super::REGISTERS {
        true => Err(CompileError::TooManyArguments),
        false => Ok(laying.layout),
    }
}
