//! Divides patches into points, lines and triangles, as Vulkan and Direct3D ask for: an edge's
//! places depend on its own level only and are the same from either end, so that patches side by
//! side fit.

use super::block::{self, Area, Word};
use super::patches::{PLACE_BYTES, PatchLayout};
use super::vertices::{GROUP, into_compute, invocation};
use crate::builder::Builder;
use crate::ir::{Alu, Shader, Spacing, Stage, Topology, Value, Width};
use crate::steps::code::{self, Counter};

/// How patches are divided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Division {
    pub domain: Topology,
    pub spacing: Spacing,
    pub is_clockwise: bool,
    pub gives_points: bool,
}

impl Division {
    /// What the two shaders around the tessellator say of it: either can.
    pub(super) fn of(control: &Shader, evaluation: &Shader) -> Self {
        let (before, after) = (&control.execution, &evaluation.execution);
        Self {
            domain: after.input,
            spacing: match before.spacing {
                Spacing::Equal => after.spacing,
                spacing => spacing,
            },
            is_clockwise: before.clockwise || after.clockwise,
            gives_points: before.point_mode || after.point_mode,
        }
    }

    /// How many vertices the primitives have that come out.
    pub(super) const fn corners(self) -> u32 {
        match (self.gives_points, self.domain) {
            (true, _) => 1,
            (false, Topology::Isolines) => 2,
            _ => 3,
        }
    }
}

/// An edge in its pieces.
#[derive(Debug, Clone, Copy)]
struct Edge {
    pieces: Value,
    /// The level, a float: the pieces between the outermost two are one part in so many.
    level: Value,
}

/// A place on an edge: how far it is from its start, and from its end.
type Between = [Value; 2];

fn float(builder: &mut Builder, number: f64) -> Value {
    builder.float(number, Width::W32)
}

fn as_float(builder: &mut Builder, number: Value) -> Value {
    builder.alu_to(Alu::UToF, &[number], Width::W32)
}

impl Edge {
    fn of(builder: &mut Builder, level: Value, spacing: Spacing) -> Self {
        let (least, most) = match spacing {
            Spacing::Equal => (1.0, 64.0),
            Spacing::FractionalOdd => (1.0, 63.0),
            Spacing::FractionalEven => (2.0, 64.0),
        };
        let [least, most] = [least, most].map(|limit| float(builder, limit));
        let level = builder.fclamp(level, least, most);
        let up = builder.alu(Alu::FCeil, &[level]);
        let pieces = builder.alu_to(Alu::FToU, &[up], Width::W32);
        let one = builder.integer(1);
        match spacing {
            Spacing::Equal => Self { pieces, level: up },
            Spacing::FractionalOdd => Self {
                pieces: builder.alu(Alu::Or, &[pieces, one]),
                level,
            },
            Spacing::FractionalEven => {
                let more = builder.iadd_constant(pieces, 1);
                let whole = builder.integer(!1);
                Self {
                    pieces: builder.alu(Alu::And, &[more, whole]),
                    level,
                }
            }
        }
    }

    /// The same edge with more than one piece, as if its level were a little more.
    fn divided(self, builder: &mut Builder, spacing: Spacing) -> Self {
        let is_one = code::is_equal(builder, self.pieces, 1);
        let least = match spacing {
            Spacing::FractionalOdd => 3,
            _ => 2,
        };
        let least = builder.integer(least);
        let pieces = builder.select(is_one, least, self.pieces);
        let level = match spacing {
            Spacing::Equal => as_float(builder, pieces),
            _ => self.level,
        };
        Self { pieces, level }
    }

    /// Where piece `number` starts. The two outermost pieces are the shorter ones; places in
    /// the second half are worked out from the end, so that both ends see the same.
    fn place(self, builder: &mut Builder, number: Value) -> Between {
        let from_end = builder.alu(Alu::ISub, &[self.pieces, number]);
        let is_late = code::less(builder, from_end, number);
        let nearer = builder.select(is_late, from_end, number);
        let one = float(builder, 1.0);
        let piece = builder.alu(Alu::FDiv, &[one, self.level]);
        let pieces = as_float(builder, self.pieces);
        let missing = builder.fsub(pieces, self.level);
        let half = float(builder, 0.5);
        let missing = builder.fmul(missing, half);
        let count = as_float(builder, nearer);
        let whole = builder.fsub(count, missing);
        let near = builder.fmul(whole, piece);
        let is_start = code::is_equal(builder, nearer, 0);
        let zero = float(builder, 0.0);
        let near = builder.select(is_start, zero, near);
        let far = builder.fsub(one, near);
        [
            builder.select(is_late, far, near),
            builder.select(is_late, near, far),
        ]
    }
}

/// A patch's edges, and how many pieces the inside has across and down.
struct Levels {
    /// Whether anything is drawn of it.
    is_drawn: Value,
    outer: [Edge; 4],
    inner: [Edge; 2],
    /// Whether the patch is left as it is, one or two triangles.
    is_whole: Value,
}

impl Levels {
    fn of(builder: &mut Builder, levels: [Value; 6], division: Division) -> Self {
        let sides = match division.domain {
            Topology::Isolines => 2,
            Topology::Triangles => 3,
            _ => 4,
        };
        let zero = float(builder, 0.0);
        let mut is_drawn = builder.truth(true);
        for &level in &levels[..sides] {
            let is_more = builder.alu(Alu::FLess, &[zero, level]);
            is_drawn = code::both(builder, is_drawn, is_more);
        }
        let mut outer = [levels[0], levels[1], levels[2], levels[3]]
            .map(|level| Edge::of(builder, level, division.spacing));
        if division.domain == Topology::Isolines {
            outer[0] = Edge::of(builder, levels[0], Spacing::Equal);
        }
        let inner = [levels[4], levels[5]].map(|level| Edge::of(builder, level, division.spacing));
        let mut is_whole = builder.truth(true);
        let insides = if sides == 4 { 2 } else { 1 };
        let edges = outer[..sides].iter().chain(&inner[..insides]);
        for edge in edges.copied().collect::<alloc::vec::Vec<_>>() {
            let is_one = code::is_equal(builder, edge.pieces, 1);
            is_whole = code::both(builder, is_whole, is_one);
        }
        let inner = inner.map(|edge| edge.divided(builder, division.spacing));
        Self {
            is_drawn,
            outer,
            inner,
            is_whole,
        }
    }

    fn around(&self, builder: &mut Builder, sides: usize) -> Value {
        let mut sum = builder.integer(0);
        for edge in &self.outer[..sides] {
            sum = builder.iadd(sum, edge.pieces);
        }
        sum
    }

    /// How many vertices and primitives a patch gives.
    fn counts(&self, builder: &mut Builder, division: Division) -> [Value; 2] {
        let (counts, whole) = match division.domain {
            Topology::Isolines => {
                let [lines, pieces] = [self.outer[0].pieces, self.outer[1].pieces];
                let ends = builder.iadd_constant(pieces, 1);
                let vertices = code::multiply(builder, lines, ends);
                let counts = [vertices, code::multiply(builder, lines, pieces)];
                (counts, counts)
            }
            Topology::Triangles => {
                let whole = [3, 1].map(|count| builder.integer(count));
                (self.triangle_counts(builder), whole)
            }
            _ => {
                let whole = [4, 2].map(|count| builder.integer(count));
                (self.quad_counts(builder), whole)
            }
        };
        let none = builder.integer(0);
        [0, 1].map(|at| {
            let count = builder.select(self.is_whole, whole[at], counts[at]);
            builder.select(self.is_drawn, count, none)
        })
    }

    /// Rings within rings of three sides, the innermost a triangle or a single vertex.
    fn triangle_counts(&self, builder: &mut Builder) -> [Value; 2] {
        let around = self.around(builder, 3);
        let inside = self.inner[0].pieces;
        let rings = code::divide(builder, inside, 2);
        let odd = code::remainder(builder, inside, 2);
        let is_odd = builder.is_nonzero(odd);
        let square = code::multiply(builder, rings, rings);
        let fewer = builder.alu(Alu::ISub, &[square, rings]);
        let even_vertices = builder.imul_constant(fewer, 3);
        let even_vertices = builder.iadd_constant(even_vertices, 1);
        let even_triangles = builder.imul_constant(fewer, 6);
        let odd_vertices = builder.imul_constant(square, 3);
        let odd_triangles = builder.imul_constant(square, 6);
        let odd_triangles = builder.iadd_constant(odd_triangles, 2u32.wrapping_neg());
        let vertices = builder.select(is_odd, odd_vertices, even_vertices);
        let triangles = builder.select(is_odd, odd_triangles, even_triangles);
        [vertices, triangles].map(|count| builder.iadd(around, count))
    }

    /// A grid with a ring of four sides around it.
    fn quad_counts(&self, builder: &mut Builder) -> [Value; 2] {
        let around = self.around(builder, 4);
        let [across, down] = self.inner.map(|edge| edge.pieces);
        let [columns, rows] = [across, down].map(|count| code::left_after(builder, count, 1));
        let vertices = code::multiply(builder, columns, rows);
        let [wide, tall] = [across, down].map(|count| code::left_after(builder, count, 2));
        let cells = code::multiply(builder, wide, tall);
        let edges = builder.iadd(wide, tall);
        let inside = builder.iadd(cells, edges);
        let triangles = builder.imul_constant(inside, 2);
        [vertices, triangles].map(|count| builder.iadd(around, count))
    }
}

fn patch_shader(
    layout: &PatchLayout,
    division: Division,
    body: impl FnOnce(&mut Builder, Value, &Levels),
) -> Shader {
    let mut builder = Builder::new(Shader::new(Stage::Compute));
    let patch = invocation(&mut builder);
    let count = block::number(&mut builder, Word::Patches);
    let is_there = code::less(&mut builder, patch, count);
    code::when(&mut builder, is_there, |builder| {
        let levels = layout.levels(builder, patch);
        let levels = Levels::of(builder, levels, division);
        body(builder, patch, &levels);
    });
    into_compute(builder.finish(), [GROUP, 1, 1])
}

/// The shader that leaves how many vertices and corners each patch gives.
pub(super) fn counting(layout: &PatchLayout, division: Division) -> Shader {
    patch_shader(layout, division, |builder, patch, levels| {
        let [vertices, primitives] = levels.counts(builder, division);
        let corners = match division.gives_points {
            true => vertices,
            false => builder.imul_constant(primitives, division.corners()),
        };
        let counts = block::area(builder, Area::PatchCounts);
        let place = code::element(builder, counts, patch, 8);
        code::store(builder, place, &[vertices, corners]);
    })
}

/// Vertices one after another on a ring that starts at `first`, by their number in the patch.
#[derive(Debug, Clone, Copy)]
struct Row {
    first: Value,
    /// Where the row's own vertices start in the ring, and how many the ring has.
    start: Value,
    around: Value,
    pieces: Value,
}

impl Row {
    fn vertex(self, builder: &mut Builder, number: Value) -> Value {
        let place = builder.iadd(self.start, number);
        let is_round = builder.alu(Alu::IEqual, &[place, self.around]);
        let zero = builder.integer(0);
        let place = builder.select(is_round, zero, place);
        builder.iadd(self.first, place)
    }
}

/// Where a patch's vertices and corners go.
struct Pen {
    division: Division,
    patch: Value,
    /// The number of the patch's first vertex among all.
    first: Value,
    places: Value,
    corners: Value,
    next_vertex: Counter,
    next_corner: Counter,
}

impl Pen {
    fn place(&self, builder: &mut Builder, at: [Value; 3]) {
        let number = self.next_vertex.add(builder, 1);
        let place = code::element(builder, self.places, number, PLACE_BYTES);
        code::store(builder, place, &[at[0], at[1], at[2], self.patch]);
        if self.division.gives_points {
            self.connect(builder, &[number]);
        }
    }

    fn connect(&self, builder: &mut Builder, vertices: &[Value]) {
        for &vertex in vertices {
            let number = self.next_corner.add(builder, 1);
            let place = code::element(builder, self.corners, number, 4);
            let vertex = builder.iadd(self.first, vertex);
            code::store(builder, place, &[vertex]);
        }
    }

    /// A triangle whose corners are given counterclockwise.
    fn triangle(&self, builder: &mut Builder, [a, b, c]: [Value; 3]) {
        if self.division.gives_points {
            return;
        }
        match self.division.is_clockwise {
            true => self.connect(builder, &[a, c, b]),
            false => self.connect(builder, &[a, b, c]),
        }
    }

    /// Fills what is between a row of an outer ring and the one beside it within.
    fn fill(&self, builder: &mut Builder, outer: Row, inner: Row) {
        self.fill_between(builder, outer, inner.pieces, |builder, number| {
            inner.vertex(builder, number)
        });
    }

    /// The same for a row of so many `pieces` whose vertices `within` gives.
    fn fill_between(
        &self,
        builder: &mut Builder,
        outer: Row,
        pieces: Value,
        within: impl Fn(&mut Builder, Value) -> Value,
    ) {
        if self.division.gives_points {
            return;
        }
        let zero = builder.integer(0);
        let [at_outer, at_inner] = [(); 2].map(|()| Counter::new(builder, zero));
        let count = builder.iadd(outer.pieces, pieces);
        code::for_each(builder, count, |builder, _| {
            let [i, j] = [at_outer, at_inner].map(|at| at.get(builder));
            let twice_and_one = |builder: &mut Builder, number: Value| {
                let twice = builder.imul_constant(number, 2);
                builder.iadd_constant(twice, 1)
            };
            let [half_i, half_j] = [i, j].map(|number| twice_and_one(builder, number));
            let middle_outer = code::multiply(builder, half_i, pieces);
            let middle_inner = code::multiply(builder, half_j, outer.pieces);
            let is_later = code::less(builder, middle_inner, middle_outer);
            let is_nearer = builder.not(is_later);
            let is_inner_done = builder.alu(Alu::IEqual, &[j, pieces]);
            let has_outer = code::less(builder, i, outer.pieces);
            let is_next = builder.alu(Alu::Or, &[is_nearer, is_inner_done]);
            let takes_outer = code::both(builder, has_outer, is_next);
            let a = outer.vertex(builder, i);
            let c = within(builder, j);
            let next_outer = builder.iadd_constant(i, 1);
            let next_inner = builder.iadd_constant(j, 1);
            let beside = outer.vertex(builder, next_outer);
            let ahead = within(builder, next_inner);
            let b = builder.select(takes_outer, beside, ahead);
            self.triangle(builder, [a, b, c]);
            let i = builder.select(takes_outer, next_outer, i);
            let j = builder.select(takes_outer, j, next_inner);
            at_outer.set(builder, i);
            at_inner.set(builder, j);
        });
    }
}

/// The shader that leaves where each patch's vertices are and which of them are connected.
pub(super) fn dividing(layout: &PatchLayout, division: Division) -> Shader {
    patch_shader(layout, division, |builder, patch, levels| {
        let sums = block::area(builder, Area::PatchSums);
        let sums = code::element(builder, sums, patch, 8);
        let sums = code::load(builder, sums, 2);
        let places = block::area(builder, Area::Places);
        let corners = block::area(builder, Area::Corners);
        let zero = builder.integer(0);
        let pen = Pen {
            division,
            patch,
            first: sums[0],
            places: code::element(builder, places, sums[0], PLACE_BYTES),
            corners: code::element(builder, corners, sums[1], 4),
            next_vertex: Counter::new(builder, zero),
            next_corner: Counter::new(builder, zero),
        };
        code::when(builder, levels.is_drawn, |builder| match division.domain {
            Topology::Isolines => divide_lines(builder, &pen, levels),
            Topology::Triangles => {
                builder.begin_if(levels.is_whole);
                whole_triangle(builder, &pen);
                builder.begin_else();
                divide_triangle(builder, &pen, levels);
                builder.end();
            }
            _ => {
                builder.begin_if(levels.is_whole);
                whole_quad(builder, &pen);
                builder.begin_else();
                divide_quad(builder, &pen, levels);
                builder.end();
            }
        });
    })
}

fn divide_lines(builder: &mut Builder, pen: &Pen, levels: &Levels) {
    let [lines, along] = [levels.outer[0], levels.outer[1]];
    let zero = float(builder, 0.0);
    code::for_each(builder, lines.pieces, |builder, line| {
        let first = pen.next_vertex.get(builder);
        let [v, _] = lines.place(builder, line);
        let ends = builder.iadd_constant(along.pieces, 1);
        code::for_each(builder, ends, |builder, number| {
            let [u, _] = along.place(builder, number);
            pen.place(builder, [u, v, zero]);
        });
        if !pen.division.gives_points {
            code::for_each(builder, along.pieces, |builder, number| {
                let from = builder.iadd(first, number);
                let to = builder.iadd_constant(from, 1);
                pen.connect(builder, &[from, to]);
            });
        }
    });
}

fn whole_triangle(builder: &mut Builder, pen: &Pen) {
    let [zero, one] = [0.0, 1.0].map(|number| float(builder, number));
    for at in [[one, zero, zero], [zero, one, zero], [zero, zero, one]] {
        pen.place(builder, at);
    }
    let corners = [0, 1, 2].map(|corner| builder.integer(corner));
    pen.triangle(builder, corners);
}

fn whole_quad(builder: &mut Builder, pen: &Pen) {
    let [zero, one] = [0.0, 1.0].map(|number| float(builder, number));
    for at in [[zero, zero], [one, zero], [one, one], [zero, one]] {
        pen.place(builder, [at[0], at[1], zero]);
    }
    for corners in [[0, 1, 2], [0, 2, 3]] {
        let corners = corners.map(|corner| builder.integer(corner));
        pen.triangle(builder, corners);
    }
}

/// Places the vertices of a ring in a triangle whose corners are `depth` of the inside's pieces
/// from the patch's.
fn place_ring(builder: &mut Builder, pen: &Pen, edges: [Edge; 3], [near, far]: [Value; 2]) {
    let spread = builder.fsub(far, near);
    for (side, edge) in edges.into_iter().enumerate() {
        code::for_each(builder, edge.pieces, |builder, number| {
            let [from_start, from_end] = edge.place(builder, number);
            let mut at = [near; 3];
            let start = builder.fmul(from_end, spread);
            let end = builder.fmul(from_start, spread);
            at[side] = builder.fadd(near, start);
            at[(side + 1) % 3] = builder.fadd(near, end);
            pen.place(builder, at);
        });
    }
}

fn divide_triangle(builder: &mut Builder, pen: &Pen, levels: &Levels) {
    let [zero, one] = [0.0, 1.0].map(|number| float(builder, number));
    let inside = levels.inner[0];
    let edges = [levels.outer[2], levels.outer[0], levels.outer[1]];
    place_ring(builder, pen, edges, [zero, one]);
    let none = builder.integer(0);
    let first_of_ring = Counter::new(builder, none);
    let is_outermost = builder.truth(true);
    let is_outermost = Counter::new(builder, is_outermost);
    let first = builder.integer(1);
    let depth = Counter::new(builder, first);
    code::repeat(builder, |builder| {
        let ring = depth.get(builder);
        let twice = builder.imul_constant(ring, 2);
        let pieces = builder.alu(Alu::ISub, &[inside.pieces, twice]);
        let [t, _] = inside.place(builder, ring);
        let two_thirds = float(builder, 2.0 / 3.0);
        let near = builder.fmul(t, two_thirds);
        let both_near = builder.fadd(near, near);
        let far = builder.fsub(one, both_near);
        let is_middle = code::is_equal(builder, pieces, 0);
        let start = pen.next_vertex.get(builder);
        builder.begin_if(is_middle);
        let third = float(builder, 1.0 / 3.0);
        pen.place(builder, [third; 3]);
        builder.begin_else();
        place_inner_ring(builder, pen, (inside, ring), pieces, [near, far]);
        builder.end();
        let outer_first = first_of_ring.get(builder);
        let outer_pieces = builder.iadd_constant(pieces, 2);
        let is_first = is_outermost.get(builder);
        let own = edges.map(|edge| builder.select(is_first, edge.pieces, outer_pieces));
        connect_rings(builder, pen, (outer_first, &own), (start, &[pieces; 3]));
        first_of_ring.set(builder, start);
        let no = builder.truth(false);
        is_outermost.set(builder, no);
        let is_last = code::is_equal(builder, pieces, 1);
        code::when(builder, is_last, |builder| {
            let corners = [0, 1, 2].map(|corner| builder.iadd_constant(start, corner));
            pen.triangle(builder, corners);
        });
        depth.add(builder, 1);
        let one = builder.integer(1);
        code::less(builder, one, pieces)
    });
}

/// Places a ring within, whose vertices are across from those of the inside's level on the
/// patch's own edges.
fn place_inner_ring(
    builder: &mut Builder,
    pen: &Pen,
    (inside, ring): (Edge, Value),
    pieces: Value,
    [near, far]: [Value; 2],
) {
    let one = float(builder, 1.0);
    let [start, _] = inside.place(builder, ring);
    let twice = builder.fadd(start, start);
    let length = builder.fsub(one, twice);
    let zero = float(builder, 0.0);
    let is_flat = builder.alu(Alu::FEqual, &[length, zero]);
    let length = builder.select(is_flat, one, length);
    let spread = builder.fsub(far, near);
    for side in 0..3 {
        code::for_each(builder, pieces, |builder, number| {
            let number = builder.iadd(ring, number);
            let along = inside.place(builder, number).map(|place| {
                let place = builder.fsub(place, start);
                let place = builder.alu(Alu::FDiv, &[place, length]);
                builder.fmul(place, spread)
            });
            let mut at = [near; 3];
            at[side] = builder.fadd(near, along[1]);
            at[(side + 1) % 3] = builder.fadd(near, along[0]);
            pen.place(builder, at);
        });
    }
}

/// Fills what is between two rings with sides of so many pieces each.
fn connect_rings(
    builder: &mut Builder,
    pen: &Pen,
    (outer_first, outer): (Value, &[Value]),
    (inner_first, inner): (Value, &[Value]),
) {
    let zero = builder.integer(0);
    let around = |builder: &mut Builder, sides: &[Value]| {
        let sum = |sum, &pieces: &Value| builder.iadd(sum, pieces);
        sides.iter().fold(zero, sum)
    };
    let around = [outer, inner].map(|sides| around(builder, sides));
    let mut starts = [zero; 2];
    for (&outer, &inner) in outer.iter().zip(inner) {
        let row = |at: usize, first: Value, pieces: Value| Row {
            first,
            start: starts[at],
            around: around[at],
            pieces,
        };
        let rows = [row(0, outer_first, outer), row(1, inner_first, inner)];
        pen.fill(builder, rows[0], rows[1]);
        starts = [
            builder.iadd(starts[0], outer),
            builder.iadd(starts[1], inner),
        ];
    }
}

fn divide_quad(builder: &mut Builder, pen: &Pen, levels: &Levels) {
    let [zero, one] = [0.0, 1.0].map(|number| float(builder, number));
    let [across, down] = levels.inner;
    let sides = [
        (levels.outer[1], false),
        (levels.outer[2], true),
        (levels.outer[3], false),
        (levels.outer[0], true),
    ];
    let mut starts = [builder.integer(0); 5];
    for (side, (edge, is_down)) in sides.into_iter().enumerate() {
        starts[side] = pen.next_vertex.get(builder);
        code::for_each(builder, edge.pieces, |builder, number| {
            let [from_start, from_end] = edge.place(builder, number);
            let at = match (side, is_down) {
                (0, _) => [from_start, zero],
                (1, _) => [one, from_start],
                (2, _) => [from_end, one],
                _ => [zero, from_end],
            };
            pen.place(builder, [at[0], at[1], zero]);
        });
    }
    starts[4] = pen.next_vertex.get(builder);
    let grid = starts[4];
    let columns = code::left_after(builder, across.pieces, 1);
    let rows = code::left_after(builder, down.pieces, 1);
    code::for_each(builder, rows, |builder, row| {
        let number = builder.iadd_constant(row, 1);
        let [v, _] = down.place(builder, number);
        code::for_each(builder, columns, |builder, column| {
            let number = builder.iadd_constant(column, 1);
            let [u, _] = across.place(builder, number);
            pen.place(builder, [u, v, zero]);
        });
    });
    let [wide, tall] = [columns, rows].map(|count| code::left_after(builder, count, 1));
    let at = |builder: &mut Builder, column: Value, row: Value| {
        let before = code::multiply(builder, row, columns);
        let number = builder.iadd(before, column);
        builder.iadd(grid, number)
    };
    code::for_each(builder, tall, |builder, row| {
        code::for_each(builder, wide, |builder, column| {
            let next_row = builder.iadd_constant(row, 1);
            let next_column = builder.iadd_constant(column, 1);
            let corners = [
                at(builder, column, row),
                at(builder, next_column, row),
                at(builder, next_column, next_row),
                at(builder, column, next_row),
            ];
            pen.triangle(builder, [corners[0], corners[1], corners[2]]);
            pen.triangle(builder, [corners[0], corners[2], corners[3]]);
        });
    });
    let around = starts[4];
    let zero = builder.integer(0);
    for (side, (edge, is_down)) in sides.into_iter().enumerate() {
        let outer = Row {
            first: zero,
            start: starts[side],
            around,
            pieces: edge.pieces,
        };
        let inner = Border {
            grid,
            columns,
            wide,
            tall,
            side,
        };
        let pieces = if is_down { tall } else { wide };
        inner.fill(builder, pen, outer, pieces);
    }
}

/// One side of a grid of vertices, gone along with the patch's edge beside it.
struct Border {
    grid: Value,
    columns: Value,
    /// The last column and the last row.
    wide: Value,
    tall: Value,
    side: usize,
}

impl Border {
    fn vertex(&self, builder: &mut Builder, number: Value) -> Value {
        let zero = builder.integer(0);
        let (column, row) = match self.side {
            0 => (number, zero),
            1 => (self.wide, number),
            2 => (builder.alu(Alu::ISub, &[self.wide, number]), self.tall),
            _ => (zero, builder.alu(Alu::ISub, &[self.tall, number])),
        };
        let before = code::multiply(builder, row, self.columns);
        let place = builder.iadd(before, column);
        builder.iadd(self.grid, place)
    }

    /// Fills what is between the patch's edge and this side.
    fn fill(&self, builder: &mut Builder, pen: &Pen, outer: Row, pieces: Value) {
        pen.fill_between(builder, outer, pieces, |builder, number| {
            self.vertex(builder, number)
        });
    }
}
