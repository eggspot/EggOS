//! What goes in and out of a stage by semantic, and the registers it goes in.

use super::usage_of;
use crate::dxbc::container::{ComponentKind, Element};
use crate::dxso::Attribute;
use crate::ir::{Slot, slot};
use crate::source::tree::Name;
use crate::source::types::{Scalar, Type};
use crate::source::{Place, Result, fault};
use alloc::string::String;
use alloc::vec::Vec;

/// What a semantic means to the pipeline. The first ones are `D3D_NAME`'s numbers.
pub(super) mod meaning {
    pub const NONE: u32 = 0;
    pub const POSITION: u32 = 1;
    pub const CLIP_DISTANCE: u32 = 2;
    pub const CULL_DISTANCE: u32 = 3;
    pub const LAYER: u32 = 4;
    pub const VIEWPORT: u32 = 5;
    pub const VERTEX: u32 = 6;
    pub const PRIMITIVE: u32 = 7;
    pub const INSTANCE: u32 = 8;
    pub const FRONT_FACE: u32 = 9;
    pub const SAMPLE: u32 = 10;
    pub const QUAD_EDGE: u32 = 11;
    pub const QUAD_INSIDE: u32 = 12;
    pub const TRIANGLE_EDGE: u32 = 13;
    pub const TRIANGLE_INSIDE: u32 = 14;
    pub const LINE_DETAIL: u32 = 15;
    pub const LINE_DENSITY: u32 = 16;
    pub const TARGET: u32 = 64;
    pub const DEPTH: u32 = 65;
    pub const COVERAGE: u32 = 66;
    pub const DEPTH_GREATER: u32 = 67;
    pub const DEPTH_LESS: u32 = 68;
    pub const STENCIL: u32 = 69;
    /// From here on the values aren't in a signature.
    pub const UNSIGNED: u32 = 1000;
    pub const DOMAIN: u32 = UNSIGNED;
    pub const GEOMETRY_INSTANCE: u32 = UNSIGNED + 1;
    pub const CONTROL_POINT: u32 = UNSIGNED + 2;
    pub const DISPATCH: u32 = UNSIGNED + 3;
    pub const GROUP: u32 = UNSIGNED + 4;
    pub const GROUP_THREAD: u32 = UNSIGNED + 5;
    pub const GROUP_INDEX: u32 = UNSIGNED + 6;
    pub const PIXEL: u32 = UNSIGNED + 7;
    pub const FACING: u32 = UNSIGNED + 8;
    pub const POINT_SIZE: u32 = UNSIGNED + 9;
    pub const POINT_COORDINATE: u32 = UNSIGNED + 10;
    /// It reads as zero, and is lost when it is written.
    pub const LOST: u32 = UNSIGNED + 11;
}

/// The register of what isn't in the register file.
const NO_REGISTER: u32 = u32::MAX;
const MOST_REGISTERS: u32 = 32;

/// A number, a vector, a matrix or an array of them with a semantic.
#[derive(Debug, Clone)]
pub(super) struct Leaf {
    pub of: Type,
    pub name: Name,
    pub index: u32,
    /// One of [`meaning`].
    pub system: u32,
    /// What its numbers are between the stages.
    pub scalar: Scalar,
    /// For each register the numbers of the value that go in it.
    pub cells: Vec<Vec<u8>>,
    /// Where each register's run of components starts.
    pub places: Vec<(u32, u8)>,
    /// How it is interpolated, as Direct3D's tokens number it.
    pub mode: u32,
    pub stream: u32,
    /// For distances, how many come before.
    pub number: u32,
    /// It lies in the registers between the stages.
    pub has_register: bool,
}

impl Leaf {
    fn width(&self) -> u8 {
        self.cells.iter().map(Vec::len).max().unwrap_or(1) as u8
    }

    /// The slot and component `component` of `register` goes to, when it is of this value.
    pub fn slot(&self, register: u32, component: u8) -> Option<(Slot, u8)> {
        let row = self
            .places
            .iter()
            .zip(&self.cells)
            .position(|(place, row)| {
                let end = place.1 + row.len() as u8;
                place.0 == register && (place.1..end).contains(&component)
            })?;
        let own = component - self.places[row].1;
        let distance = |first: Slot| {
            let before: usize = self.cells[..row].iter().map(Vec::len).sum();
            let number = self.number + crate::ir::number(before) + u32::from(own);
            (first + (number / 4) as Slot, (number % 4) as u8)
        };
        Some(match self.system {
            meaning::NONE => (register as Slot, component),
            meaning::POSITION => (slot::POSITION, own),
            meaning::CLIP_DISTANCE => distance(slot::CLIP_DISTANCE),
            meaning::CULL_DISTANCE => distance(slot::CULL_DISTANCE),
            meaning::LAYER => (slot::LAYER, 0),
            meaning::VIEWPORT => (slot::VIEWPORT, 0),
            meaning::PRIMITIVE => (slot::PRIMITIVE_ID, 0),
            _ => return None,
        })
    }
}

/// How the registers of a stage's side are given out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Packing {
    /// One for each vector: what a vertex shader reads.
    Apart,
    /// As the semantics are numbered: what a pixel shader writes.
    Numbered,
    /// Several values share one: what goes between stages.
    Together,
}

#[derive(Debug, Clone, Copy, Default)]
struct Row {
    /// What is in each component: a value of the program's or one the pipeline knows.
    taken: [Option<bool>; 4],
    mode: Option<u32>,
}

/// Whether `width` components from `column` on are free in a register. The program's own values
/// lie before those the pipeline knows, unless these are tessellation factors.
fn fits(row: &Row, leaf: &Leaf, column: usize, width: usize) -> bool {
    let is_factor = (meaning::QUAD_EDGE..=meaning::LINE_DENSITY).contains(&leaf.system);
    let is_system = leaf.system != meaning::NONE;
    let is_free = row.taken[column..column + width]
        .iter()
        .all(Option::is_none);
    let is_ordered = match is_system {
        true => row.taken[column + width..]
            .iter()
            .all(|cell| *cell != Some(false)),
        false => row.taken[..column].iter().all(|cell| *cell != Some(true)),
    };
    is_free && (is_ordered || is_factor) && row.mode.is_none_or(|mode| mode == leaf.mode)
}

/// Gives each value its registers, those from `first` on; how many are taken then.
pub(super) fn pack(leaves: &mut [Leaf], packing: Packing, first: u32, place: Place) -> Result<u32> {
    let is_generated = |leaf: &Leaf| matches!(leaf.system, meaning::FRONT_FACE | meaning::SAMPLE);
    let mut rows: Vec<Row> = Vec::new();
    for turn in [false, true] {
        for leaf in leaves.iter_mut().filter(|leaf| is_generated(leaf) == turn) {
            let count = leaf.cells.len();
            if !leaf.has_register {
                if leaf.places.is_empty() {
                    leaf.places = alloc::vec![(NO_REGISTER, 0); count];
                }
                continue;
            }
            if packing == Packing::Numbered {
                leaf.places = (leaf.index..)
                    .map(|number| (number, 0))
                    .take(count)
                    .collect();
                continue;
            }
            let width = usize::from(leaf.width()).min(4);
            let is_tight = packing == Packing::Together;
            let start = if is_tight { 0 } else { rows.len() };
            let columns = if is_tight { 5 - width } else { 1 };
            let found = (start..=rows.len()).find_map(|row| {
                let own = rows.get(row..rows.len().min(row + count)).unwrap_or(&[]);
                (0..columns)
                    .find(|&column| own.iter().all(|row| fits(row, leaf, column, width)))
                    .map(|column| (row, column))
            });
            let Some((row, column)) = found else {
                return fault(place, "a value between stages has no room");
            };
            if rows.len() < row + count {
                rows.resize(row + count, Row::default());
            }
            for own in &mut rows[row..row + count] {
                own.taken[column..column + width].fill(Some(leaf.system != meaning::NONE));
                own.mode = Some(leaf.mode);
            }
            leaf.places = (row..row + count)
                .map(|row| (first + crate::ir::number(row), column as u8))
                .collect();
        }
    }
    let taken = first + crate::ir::number(rows.len());
    match taken > MOST_REGISTERS {
        true => fault(place, "too many values go between stages"),
        false => Ok(taken),
    }
}

/// The entries of a signature, as the program is told them.
pub(super) fn elements(leaves: &[Leaf]) -> Vec<Element> {
    let mut elements = Vec::new();
    for leaf in leaves.iter().filter(|leaf| leaf.system < meaning::UNSIGNED) {
        for (row, (&(register, column), cells)) in (0..).zip(leaf.places.iter().zip(&leaf.cells)) {
            let mask = ((1u8 << cells.len()) - 1) << column;
            elements.push(Element {
                name: String::from(&*leaf.name),
                index: leaf.index + row,
                system: match (leaf.system, leaf.index + row) {
                    (meaning::LINE_DENSITY, 1) => meaning::LINE_DETAIL,
                    (system, _) => system,
                },
                kind: match leaf.scalar {
                    of if of.is_float() => ComponentKind::Float,
                    of if of.is_signed() => ComponentKind::Signed,
                    _ => ComponentKind::Unsigned,
                },
                register,
                mask,
                used: mask,
                stream: leaf.stream,
            });
        }
    }
    elements
}

/// The vertex elements a Direct3D 9 shader reads.
pub(super) fn attributes(leaves: &[Leaf]) -> Vec<Attribute> {
    leaves
        .iter()
        .filter_map(|leaf| Some((leaf, usage_of(&leaf.name)?)))
        .flat_map(|(leaf, usage)| {
            (leaf.index..)
                .zip(&leaf.places)
                .map(move |(index, &(register, _))| Attribute {
                    usage,
                    index,
                    register,
                })
        })
        .collect()
}
