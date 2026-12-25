//! Which vertices the primitives of a draw have.

use crate::builder::Builder;
use crate::ir::{Alu, Value};
use crate::steps::code;
use alloc::vec::Vec;

/// How vertices one after another make primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Assembly {
    Points,
    Lines,
    LineStrip,
    LineLoop,
    Triangles,
    TriangleStrip,
    TriangleFan,
    LinesAdjacency,
    LineStripAdjacency,
    TrianglesAdjacency,
    TriangleStripAdjacency,
    /// Two triangles for four vertices.
    Quads,
    QuadStrip,
    /// Patches of so many vertices.
    Patches(u8),
}

impl Assembly {
    /// How many vertices a primitive has, its neighbours' counted in.
    pub const fn corners(self) -> u32 {
        match self {
            Self::Points => 1,
            Self::Lines | Self::LineStrip | Self::LineLoop => 2,
            Self::Triangles
            | Self::TriangleStrip
            | Self::TriangleFan
            | Self::Quads
            | Self::QuadStrip => 3,
            Self::LinesAdjacency | Self::LineStripAdjacency => 4,
            Self::TrianglesAdjacency | Self::TriangleStripAdjacency => 6,
            Self::Patches(vertices) => vertices as u32,
        }
    }

    /// Which of the corners are the primitive's own.
    pub(super) const fn own_corners(self) -> &'static [u32] {
        match self {
            Self::Points => &[0],
            Self::Lines | Self::LineStrip | Self::LineLoop => &[0, 1],
            Self::LinesAdjacency | Self::LineStripAdjacency => &[1, 2],
            Self::TrianglesAdjacency | Self::TriangleStripAdjacency => &[0, 2, 4],
            _ => &[0, 1, 2],
        }
    }

    /// At most how many corners are listed for each vertex drawn.
    pub(super) const fn most_corners_of_a_vertex(self) -> u32 {
        match self {
            Self::Points
            | Self::Lines
            | Self::Triangles
            | Self::LinesAdjacency
            | Self::TrianglesAdjacency
            | Self::Patches(_) => 1,
            Self::LineStrip | Self::LineLoop | Self::Quads => 2,
            Self::TriangleStrip
            | Self::TriangleFan
            | Self::QuadStrip
            | Self::TriangleStripAdjacency => 3,
            Self::LineStripAdjacency => 4,
        }
    }

    /// How many primitives so many vertices make.
    pub(super) fn count(self, builder: &mut Builder, vertices: Value) -> Value {
        match self {
            Self::Points => vertices,
            Self::LineStrip => code::left_after(builder, vertices, 1),
            Self::LineLoop => {
                let is_one = code::is_equal(builder, vertices, 1);
                let none = builder.integer(0);
                builder.select(is_one, none, vertices)
            }
            Self::TriangleStrip | Self::TriangleFan => code::left_after(builder, vertices, 2),
            Self::LineStripAdjacency => code::left_after(builder, vertices, 3),
            Self::TriangleStripAdjacency => {
                let left = code::left_after(builder, vertices, 4);
                code::divide(builder, left, 2)
            }
            Self::Quads => {
                let quads = code::divide(builder, vertices, 4);
                builder.imul_constant(quads, 2)
            }
            Self::QuadStrip => {
                let pairs = code::divide(builder, vertices, 2);
                let quads = code::left_after(builder, pairs, 1);
                builder.imul_constant(quads, 2)
            }
            Self::Lines
            | Self::Triangles
            | Self::LinesAdjacency
            | Self::TrianglesAdjacency
            | Self::Patches(_) => code::divide(builder, vertices, self.corners()),
        }
    }

    /// The vertices of `primitive`, by their places in the draw. The one that gives the flat
    /// inputs is the first, or the last where `provokes_last`.
    pub(super) fn vertices(
        self,
        builder: &mut Builder,
        primitive: Value,
        vertices: Value,
        provokes_last: bool,
    ) -> Vec<Value> {
        let further = |builder: &mut Builder, from: Value, by: &[u32]| -> Vec<Value> {
            by.iter()
                .map(|&by| builder.iadd_constant(from, by))
                .collect()
        };
        let is_odd = |builder: &mut Builder| {
            let odd = code::remainder(builder, primitive, 2);
            builder.is_nonzero(odd)
        };
        match self {
            Self::Points | Self::LineStrip | Self::LineStripAdjacency => {
                let by: Vec<u32> = (0..self.corners()).collect();
                further(builder, primitive, &by)
            }
            Self::LineLoop => {
                let next = builder.iadd_constant(primitive, 1);
                let is_last = builder.alu(Alu::IEqual, &[next, vertices]);
                let first = builder.integer(0);
                alloc::vec![primitive, builder.select(is_last, first, next)]
            }
            Self::TriangleStrip => {
                let own = further(builder, primitive, &[0, 1, 2]);
                let is_odd = is_odd(builder);
                let turned = match provokes_last {
                    true => [own[1], own[0], own[2]],
                    false => [own[0], own[2], own[1]],
                };
                (0..3)
                    .map(|corner| builder.select(is_odd, turned[corner], own[corner]))
                    .collect()
            }
            Self::TriangleFan => {
                let rim = further(builder, primitive, &[1, 2]);
                let middle = builder.integer(0);
                match provokes_last {
                    true => alloc::vec![middle, rim[0], rim[1]],
                    false => alloc::vec![rim[0], rim[1], middle],
                }
            }
            Self::TriangleStripAdjacency => {
                self.strip_with_neighbours(builder, primitive, vertices)
            }
            Self::Quads | Self::QuadStrip => {
                let quad = code::divide(builder, primitive, 2);
                let step = if self == Self::Quads { 4 } else { 2 };
                let places = match (self, provokes_last) {
                    (Self::Quads, false) => [[0, 1, 2], [0, 2, 3]],
                    (Self::Quads, true) => [[0, 1, 3], [1, 2, 3]],
                    (_, false) => [[0, 1, 3], [0, 3, 2]],
                    (_, true) => [[0, 1, 3], [2, 0, 3]],
                };
                let first = builder.imul_constant(quad, step);
                let [even, odd] = places.map(|places| further(builder, first, &places));
                let is_odd = is_odd(builder);
                even.into_iter()
                    .zip(odd)
                    .map(|(even, odd)| builder.select(is_odd, odd, even))
                    .collect()
            }
            Self::Lines
            | Self::Triangles
            | Self::LinesAdjacency
            | Self::TrianglesAdjacency
            | Self::Patches(_) => {
                let first = builder.imul_constant(primitive, self.corners());
                let by: Vec<u32> = (0..self.corners()).collect();
                further(builder, first, &by)
            }
        }
    }

    /// A triangle of a strip with neighbours: every other vertex is one's across an edge, and
    /// the first and the last triangle have theirs elsewhere.
    fn strip_with_neighbours(
        self,
        builder: &mut Builder,
        primitive: Value,
        vertices: Value,
    ) -> Vec<Value> {
        let start = builder.imul_constant(primitive, 2);
        let [
            first,
            second,
            across_third,
            third,
            across_last,
            across_second,
        ] = [0, 2, 3, 4, 5, 6].map(|by| builder.iadd_constant(start, by));
        let count = self.count(builder, vertices);
        let next = builder.iadd_constant(primitive, 1);
        let is_last = builder.alu(Alu::IEqual, &[next, count]);
        let is_first = code::is_equal(builder, primitive, 0);
        let one = builder.integer(1);
        let two = builder.integer(2);
        let before = builder.alu(Alu::ISub, &[start, two]);
        let before = builder.select(is_first, one, before);
        let ahead = builder.select(is_last, across_last, across_second);
        let odd = code::remainder(builder, primitive, 2);
        let is_odd = builder.is_nonzero(odd);
        let even = [first, before, second, ahead, third, across_third];
        let odd = [second, before, first, across_third, third, ahead];
        (0..6)
            .map(|corner| builder.select(is_odd, odd[corner], even[corner]))
            .collect()
    }
}
