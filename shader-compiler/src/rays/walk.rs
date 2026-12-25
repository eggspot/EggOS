//! Follows a ray through a structure of instances and the structures below, nearest boxes first.
//! Where it stands is in local arrays, so that the shader can look at each candidate in between.

use super::memory::{self, LEAF, NONE, ROOT, instance, leaf, node};
use crate::builder::Builder;
use crate::formulas::choose;
use crate::ir::{Alu, HitProperty, Kind, Label, Local, Value, Width};
use crate::steps::code::{self, Counter};
use alloc::vec::Vec;

/// A tree's depth is at most the bits of a place's code and of a leaf's number, which part leaves
/// with the same code; each level leaves one node for later, in both structures.
const STACK: u32 = 2 * (30 + super::build::MOST_LEAVES.trailing_zeros());

/// One over the direction along an axis the ray doesn't move on: finite, so that a ray on a box's
/// very side is still in it.
const MOST_INVERSE: f64 = 1e30;

/// What a ray or an instance asks for, in SPIR-V's and Direct3D's bits.
pub(super) mod flags {
    pub const OPAQUE: u32 = 1;
    pub const NOT_OPAQUE: u32 = 1 << 1;
    pub const FIRST_HIT_ENDS: u32 = 1 << 2;
    pub const NO_CLOSEST_SHADER: u32 = 1 << 3;
    pub const CULL_BACK: u32 = 1 << 4;
    pub const CULL_FRONT: u32 = 1 << 5;
    pub const CULL_OPAQUE: u32 = 1 << 6;
    pub const CULL_NOT_OPAQUE: u32 = 1 << 7;
    pub const SKIP_TRIANGLES: u32 = 1 << 8;
    pub const SKIP_BOXES: u32 = 1 << 9;

    pub const INSTANCE_NOT_CULLED: u32 = 1 << 24;
    pub const INSTANCE_TURNED: u32 = 1 << 25;
    pub const INSTANCE_OPAQUE: u32 = 1 << 26;
    pub const INSTANCE_NOT_OPAQUE: u32 = 1 << 27;
}

/// The words of a walk, by their places.
mod word {
    pub const ORIGIN: u32 = 0;
    pub const LEAST: u32 = 3;
    pub const DIRECTION: u32 = 4;
    /// The distance of the closest hit so far, or the greatest asked for.
    pub const MOST: u32 = 7;
    pub const FLAGS: u32 = 8;
    pub const MASK: u32 = 9;
    pub const NODE: u32 = 10;
    /// How much is on the stack, and how much was when the instance was entered.
    pub const DEPTH: u32 = 11;
    pub const FLOOR: u32 = 12;
    pub const IS_DONE: u32 = 13;
    /// Addresses take two words: the structure of instances, the one the walk is in, and the
    /// instance, or zero outside of one.
    pub const TOP: u32 = 14;
    pub const BASE: u32 = 16;
    pub const INSTANCE: u32 = 18;
    pub const INSTANCE_FLAGS: u32 = 20;
    /// The ray as the structure sees it: one over its direction, the axis it goes along most
    /// and the two beside it, and how it is sheared to go along that one only.
    pub const OWN_ORIGIN: u32 = 21;
    pub const INVERSE: u32 = 24;
    pub const AXES: u32 = 27;
    pub const SHEAR: u32 = 30;
    pub const CANDIDATE: u32 = 33;
    pub const COMMITTED: u32 = CANDIDATE + super::hit::WORDS;
    pub const COUNT: u32 = COMMITTED + super::hit::WORDS;
}

/// The words of a hit.
pub(super) mod hit {
    /// For a candidate 0 is a triangle and 1 a box; for a committed hit 0 is none, 1 a triangle
    /// and 2 one that a shader reported.
    pub const KIND: u32 = 0;
    pub const LEAF: u32 = 1;
    pub const INSTANCE: u32 = 3;
    pub const BARYCENTRICS: u32 = 5;
    pub const IS_FRONT: u32 = 7;
    pub const IS_OPAQUE: u32 = 8;
    pub const DISTANCE: u32 = 9;
    pub const WORDS: u32 = 10;
}

pub(super) const TRIANGLE: u32 = 1;
pub(super) const REPORTED: u32 = 2;

/// The state of one of a shader's walks.
#[derive(Debug, Clone, Copy)]
pub(super) struct Walk {
    words: Local,
    stack: Local,
    /// Which of them.
    number: Value,
}

/// Room for the state of `count` walks.
pub(super) fn locals(builder: &mut Builder, count: u32) -> [Local; 2] {
    [word::COUNT, STACK].map(|words| builder.local(Width::W32, words * count))
}

/// A ray as shaders give it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Ray {
    /// The address of the structure, 64 bits.
    pub structure: Value,
    pub flags: Value,
    pub mask: Value,
    /// The origin, least distance, direction and greatest distance.
    pub numbers: [Value; 8],
}

struct TriangleHit {
    is_hit: Value,
    distance: Value,
    barycentrics: [Value; 2],
    is_front: Value,
}

fn has(builder: &mut Builder, flags: Value, flag: u32) -> Value {
    let flag = builder.integer(flag);
    let bit = builder.alu(Alu::And, &[flags, flag]);
    builder.is_nonzero(bit)
}

fn either(builder: &mut Builder, a: Value, b: Value) -> Value {
    builder.alu(Alu::Or, &[a, b])
}

fn unless(builder: &mut Builder, a: Value, b: Value) -> Value {
    let b = builder.not(b);
    code::both(builder, a, b)
}

impl Walk {
    pub(super) const fn of([words, stack]: [Local; 2], number: Value) -> Self {
        Self {
            words,
            stack,
            number,
        }
    }

    fn place(self, builder: &mut Builder, count: u32, place: u32) -> Value {
        let first = builder.imul_constant(self.number, count);
        builder.iadd_constant(first, place)
    }

    fn get(self, builder: &mut Builder, place: u32) -> Value {
        let place = self.place(builder, word::COUNT, place);
        builder.read_local(self.words, place)
    }

    fn set(self, builder: &mut Builder, place: u32, value: Value) {
        let place = self.place(builder, word::COUNT, place);
        builder.write_local(self.words, place, value);
    }

    fn set_known(self, builder: &mut Builder, place: u32, value: u32) {
        let value = builder.integer(value);
        self.set(builder, place, value);
    }

    fn three(self, builder: &mut Builder, place: u32) -> [Value; 3] {
        [0, 1, 2].map(|axis| self.get(builder, place + axis))
    }

    fn set_all(self, builder: &mut Builder, place: u32, values: &[Value]) {
        for (place, &value) in (place..).zip(values) {
            self.set(builder, place, value);
        }
    }

    fn address(self, builder: &mut Builder, place: u32) -> Value {
        let [low, high] = [0, 1].map(|half| self.get(builder, place + half));
        code::join(builder, low, high)
    }

    fn set_address(self, builder: &mut Builder, place: u32, address: Value) {
        let halves = code::halves(builder, address);
        self.set_all(builder, place, &halves);
    }

    fn is_inside(self, builder: &mut Builder) -> Value {
        let [low, high] = [0, 1].map(|half| self.get(builder, word::INSTANCE + half));
        let any = either(builder, low, high);
        builder.is_nonzero(any)
    }

    pub(super) fn start(self, builder: &mut Builder, ray: &Ray) {
        self.set_all(builder, word::ORIGIN, &ray.numbers);
        self.set(builder, word::FLAGS, ray.flags);
        self.set(builder, word::MASK, ray.mask);
        self.set_known(builder, word::NODE, ROOT);
        for place in [word::DEPTH, word::FLOOR] {
            self.set_known(builder, place, 0);
        }
        for place in word::INSTANCE..=word::INSTANCE_FLAGS {
            self.set_known(builder, place, 0);
        }
        self.set_address(builder, word::TOP, ray.structure);
        self.set_address(builder, word::BASE, ray.structure);
        for place in word::CANDIDATE..word::COUNT {
            self.set_known(builder, place, 0);
        }
        let is_there = memory::is_address(builder, ray.structure);
        let [no, yes] = [0, 1].map(|word| builder.integer(word));
        let is_done = builder.select(is_there, no, yes);
        self.set(builder, word::IS_DONE, is_done);
        let [x, y, z, _, across, up, ahead, _] = ray.numbers;
        self.see(builder, [x, y, z], [across, up, ahead]);
    }

    pub(super) fn terminate(self, builder: &mut Builder) {
        self.set_known(builder, word::IS_DONE, 1);
    }

    /// Whether the walk has no more candidates to look for.
    pub(super) fn is_over(self, builder: &mut Builder) -> Value {
        let is_done = self.get(builder, word::IS_DONE);
        builder.is_nonzero(is_done)
    }

    /// Takes the ray as the structure sees it that the walk is in now.
    fn see(self, builder: &mut Builder, origin: [Value; 3], direction: [Value; 3]) {
        self.set_all(builder, word::OWN_ORIGIN, &origin);
        let one = builder.float(1.0, Width::W32);
        let [least, most] = [-MOST_INVERSE, MOST_INVERSE].map(|by| builder.float(by, Width::W32));
        let inverse = direction.map(|along| {
            let inverse = builder.alu(Alu::FDiv, &[one, along]);
            builder.fclamp(inverse, least, most)
        });
        self.set_all(builder, word::INVERSE, &inverse);
        let [x, y, z] = direction.map(|along| builder.alu(Alu::FAbs, &[along]));
        let [zero, first, second] = [0, 1, 2].map(|axis| builder.integer(axis));
        let is_second = builder.alu(Alu::FLess, &[x, y]);
        let larger = builder.select(is_second, y, x);
        let axis = builder.select(is_second, first, zero);
        let is_third = builder.alu(Alu::FLess, &[larger, z]);
        let main = builder.select(is_third, second, axis);
        let next = [first, second, zero];
        let after = choose(builder, &next, main);
        let last = choose(builder, &next, after);
        let along = choose(builder, &direction, main);
        let none = builder.float(0.0, Width::W32);
        let is_back = builder.alu(Alu::FLess, &[along, none]);
        let across = builder.select(is_back, last, after);
        let up = builder.select(is_back, after, last);
        self.set_all(builder, word::AXES, &[across, up, main]);
        let scale = builder.alu(Alu::FDiv, &[one, along]);
        let shear = [across, up].map(|axis| {
            let part = choose(builder, &direction, axis);
            builder.fmul(part, scale)
        });
        self.set_all(builder, word::SHEAR, &[shear[0], shear[1], scale]);
    }

    /// Goes on to the next candidate that the shader has to look at; whether there is one.
    pub(super) fn proceed(self, builder: &mut Builder) -> Value {
        let zero = builder.integer(0);
        let is_found = Counter::new(builder, zero);
        let end = builder.begin_block();
        let is_done = self.get(builder, word::IS_DONE);
        let is_done = builder.is_nonzero(is_done);
        leave_when(builder, is_done, end);
        let (again, _) = builder.begin_loop(Vec::new());
        let child = self.get(builder, word::NODE);
        let is_none = code::is_equal(builder, child, NONE);
        builder.begin_if(is_none);
        self.go_back(builder, end);
        builder.begin_else();
        let is_leaf = has(builder, child, LEAF);
        let base = self.address(builder, word::BASE);
        let address = memory::child_address(builder, base, child);
        builder.begin_if(is_leaf);
        self.set_known(builder, word::NODE, NONE);
        let is_inside = self.is_inside(builder);
        builder.begin_if(is_inside);
        self.test_leaf(builder, address, is_found, end);
        builder.begin_else();
        self.enter(builder, address);
        builder.end();
        builder.begin_else();
        self.test_node(builder, address);
        builder.end();
        builder.end();
        builder.branch(again, Vec::new());
        builder.end();
        builder.effect(Kind::Unreachable);
        builder.end();
        let is_found = is_found.get(builder);
        builder.is_nonzero(is_found)
    }

    /// Takes the node left last; out of the instance when it has none left, and to `end` after
    /// the last of all.
    fn go_back(self, builder: &mut Builder, end: Label) {
        let depth = self.get(builder, word::DEPTH);
        let floor = self.get(builder, word::FLOOR);
        let has_none = builder.alu(Alu::IEqual, &[depth, floor]);
        builder.begin_if(has_none);
        let is_inside = self.is_inside(builder);
        let is_outside = builder.not(is_inside);
        code::when(builder, is_outside, |builder| {
            self.terminate(builder);
            builder.branch(end, Vec::new());
        });
        let top = self.address(builder, word::TOP);
        self.set_address(builder, word::BASE, top);
        for place in [word::INSTANCE, word::INSTANCE + 1, word::FLOOR] {
            self.set_known(builder, place, 0);
        }
        let origin = self.three(builder, word::ORIGIN);
        let direction = self.three(builder, word::DIRECTION);
        self.see(builder, origin, direction);
        builder.begin_else();
        let last = builder.iadd_constant(depth, 1u32.wrapping_neg());
        self.set(builder, word::DEPTH, last);
        let place = self.stack_place(builder, last);
        let child = builder.read_local(self.stack, place);
        self.set(builder, word::NODE, child);
        builder.end();
    }

    fn stack_place(self, builder: &mut Builder, depth: Value) -> Value {
        let first = builder.imul_constant(self.number, STACK);
        builder.iadd(first, depth)
    }

    fn enter(self, builder: &mut Builder, address: Value) {
        let place = code::after_known(builder, address, instance::CUSTOM);
        let words = code::load(builder, place, 6);
        let shift = builder.integer(24);
        let own = builder.alu(Alu::ShiftRight, &[words[0], shift]);
        let mask = self.get(builder, word::MASK);
        let common = builder.alu(Alu::And, &[own, mask]);
        let is_seen = builder.is_nonzero(common);
        code::when(builder, is_seen, |builder| {
            let matrix = memory::matrix(builder, address);
            let origin = self.three(builder, word::ORIGIN);
            let direction = self.three(builder, word::DIRECTION);
            let origin = memory::transform(builder, &matrix, origin, true);
            let direction = memory::transform(builder, &matrix, direction, false);
            self.see(builder, origin, direction);
            self.set_address(builder, word::INSTANCE, address);
            self.set(builder, word::INSTANCE_FLAGS, words[1]);
            self.set_all(builder, word::BASE, &words[4..6]);
            let depth = self.get(builder, word::DEPTH);
            self.set(builder, word::FLOOR, depth);
            self.set_known(builder, word::NODE, ROOT);
        });
    }

    fn test_node(self, builder: &mut Builder, address: Value) {
        let words = code::load(builder, address, 14);
        let origin = self.three(builder, word::OWN_ORIGIN);
        let inverse = self.three(builder, word::INVERSE);
        let [least, most] = [word::LEAST, word::MOST].map(|place| self.get(builder, place));
        let none = builder.integer(NONE);
        let first_child = node::CHILDREN as usize / 4;
        let tested = [0, 1].map(|child: usize| {
            let corners = &words[child * 6..child * 6 + 6];
            let (is_hit, near) = test_box(builder, corners, (origin, inverse), [least, most]);
            let own = words[first_child + child];
            let is_there = builder.alu(Alu::INotEqual, &[own, none]);
            (code::both(builder, is_hit, is_there), near, own)
        });
        let [(is_left, near_left, left), (is_right, near_right, right)] = tested;
        let is_both = code::both(builder, is_left, is_right);
        let is_right_nearer = builder.alu(Alu::FLess, &[near_right, near_left]);
        let nearer = builder.select(is_right_nearer, right, left);
        let farther = builder.select(is_right_nearer, left, right);
        let only = builder.select(is_right, right, none);
        let only = builder.select(is_left, left, only);
        let next = builder.select(is_both, nearer, only);
        self.set(builder, word::NODE, next);
        code::when(builder, is_both, |builder| {
            let depth = self.get(builder, word::DEPTH);
            let place = self.stack_place(builder, depth);
            builder.write_local(self.stack, place, farther);
            let depth = builder.iadd_constant(depth, 1);
            self.set(builder, word::DEPTH, depth);
        });
    }

    fn test_leaf(self, builder: &mut Builder, address: Value, is_found: Counter, end: Label) {
        let words = code::load(builder, address, 11);
        let geometry = words[leaf::GEOMETRY_WORD];
        let flags = self.get(builder, word::FLAGS);
        let own_flags = self.get(builder, word::INSTANCE_FLAGS);
        let mut is_opaque = has(builder, geometry, leaf::IS_OPAQUE);
        for (from, yes, no) in [
            (
                own_flags,
                flags::INSTANCE_OPAQUE,
                flags::INSTANCE_NOT_OPAQUE,
            ),
            (flags, flags::OPAQUE, flags::NOT_OPAQUE),
        ] {
            let yes = has(builder, from, yes);
            let no = has(builder, from, no);
            is_opaque = either(builder, is_opaque, yes);
            is_opaque = unless(builder, is_opaque, no);
        }
        let is_box = has(builder, geometry, leaf::IS_BOX);
        let choices = [
            (is_opaque, flags::CULL_OPAQUE, flags::CULL_NOT_OPAQUE),
            (is_box, flags::SKIP_BOXES, flags::SKIP_TRIANGLES),
        ];
        let mut is_left_out = builder.truth(false);
        for (condition, yes, no) in choices {
            let yes = has(builder, flags, yes);
            let no = has(builder, flags, no);
            let is_it = builder.select(condition, yes, no);
            is_left_out = either(builder, is_left_out, is_it);
        }
        let is_wanted = builder.not(is_left_out);
        builder.begin_if(is_wanted);
        let [no, yes] = [0, 1].map(|word| builder.integer(word));
        let opaque = builder.select(is_opaque, yes, no);
        self.set(builder, word::CANDIDATE + hit::IS_OPAQUE, opaque);
        self.set_address(builder, word::CANDIDATE + hit::LEAF, address);
        let own = [0, 1].map(|half| self.get(builder, word::INSTANCE + half));
        self.set_all(builder, word::CANDIDATE + hit::INSTANCE, &own);
        builder.begin_if(is_box);
        self.set(builder, word::CANDIDATE + hit::KIND, yes);
        is_found.set(builder, yes);
        builder.branch(end, Vec::new());
        builder.begin_else();
        self.set(builder, word::CANDIDATE + hit::KIND, no);
        let corners = [0, 4, 8].map(|first| [0, 1, 2].map(|axis: usize| words[first + axis]));
        let found = self.test_triangle(builder, corners);
        let is_turned = has(builder, own_flags, flags::INSTANCE_TURNED);
        let is_front = builder.alu(Alu::Xor, &[found.is_front, is_turned]);
        let culls = [flags::CULL_FRONT, flags::CULL_BACK].map(|flag| has(builder, flags, flag));
        let is_culled = builder.select(is_front, culls[0], culls[1]);
        let is_never = has(builder, own_flags, flags::INSTANCE_NOT_CULLED);
        let is_culled = unless(builder, is_culled, is_never);
        let is_hit = unless(builder, found.is_hit, is_culled);
        builder.begin_if(is_hit);
        let front = builder.select(is_front, yes, no);
        let [u, v] = found.barycentrics;
        self.set_all(
            builder,
            word::CANDIDATE + hit::BARYCENTRICS,
            &[u, v, front, opaque, found.distance],
        );
        builder.begin_if(is_opaque);
        self.commit(builder, TRIANGLE, found.distance);
        let is_done = self.get(builder, word::IS_DONE);
        let is_done = builder.is_nonzero(is_done);
        leave_when(builder, is_done, end);
        builder.begin_else();
        is_found.set(builder, yes);
        builder.branch(end, Vec::new());
        builder.end();
        builder.end();
        builder.end();
        builder.end();
    }

    /// Sven Woop's watertight test: the triangle is sheared so that the ray goes along one axis,
    /// and an edge that two triangles share gives both the same number.
    fn test_triangle(self, builder: &mut Builder, corners: [[Value; 3]; 3]) -> TriangleHit {
        let origin = self.three(builder, word::OWN_ORIGIN);
        let axes = self.three(builder, word::AXES);
        let [shear_across, shear_up, scale] = self.three(builder, word::SHEAR);
        let was_exact = builder.set_exact(true);
        let sheared = corners.map(|corner| {
            let mut from_origin = corner;
            for (own, origin) in from_origin.iter_mut().zip(origin) {
                *own = builder.fsub(*own, origin);
            }
            let [x, y, z] = axes.map(|axis| choose(builder, &from_origin, axis));
            let by = builder.fmul(shear_across, z);
            let x = builder.fsub(x, by);
            let by = builder.fmul(shear_up, z);
            [x, builder.fsub(y, by), builder.fmul(scale, z)]
        });
        let [a, b, c] = sheared;
        let edge = |builder: &mut Builder, from: [Value; 3], to: [Value; 3]| {
            let one = builder.fmul(from[0], to[1]);
            let other = builder.fmul(from[1], to[0]);
            builder.fsub(one, other)
        };
        let weights = [
            edge(builder, c, b),
            edge(builder, a, c),
            edge(builder, b, a),
        ];
        builder.set_exact(was_exact);
        let zero = builder.float(0.0, Width::W32);
        let mut is_any_less = builder.truth(false);
        let mut is_any_more = builder.truth(false);
        for &weight in &weights {
            let is_less = builder.alu(Alu::FLess, &[weight, zero]);
            let is_more = builder.alu(Alu::FLess, &[zero, weight]);
            is_any_less = either(builder, is_any_less, is_less);
            is_any_more = either(builder, is_any_more, is_more);
        }
        let is_on_both_sides = code::both(builder, is_any_less, is_any_more);
        let whole = builder.sum(&weights);
        let is_area = builder.alu(Alu::FNotEqual, &[whole, zero]);
        let depths = [a[2], b[2], c[2]];
        let distance = builder.dot(&weights, &depths);
        let distance = builder.alu(Alu::FDiv, &[distance, whole]);
        let [least, most] = [word::LEAST, word::MOST].map(|place| self.get(builder, place));
        let is_after = builder.alu(Alu::FLess, &[least, distance]);
        let is_before = builder.alu(Alu::FLess, &[distance, most]);
        let is_within = code::both(builder, is_after, is_before);
        let is_hit = unless(builder, is_area, is_on_both_sides);
        TriangleHit {
            is_hit: code::both(builder, is_hit, is_within),
            distance,
            barycentrics: [1, 2]
                .map(|corner: usize| builder.alu(Alu::FDiv, &[weights[corner], whole])),
            is_front: builder.alu(Alu::FLess, &[zero, whole]),
        }
    }

    /// Makes the candidate the closest hit, as `kind` and at `distance`; it is the last where
    /// the ray wants only one.
    pub(super) fn commit(self, builder: &mut Builder, kind: u32, distance: Value) {
        for place in hit::LEAF..hit::DISTANCE {
            let own = self.get(builder, word::CANDIDATE + place);
            self.set(builder, word::COMMITTED + place, own);
        }
        self.set_known(builder, word::COMMITTED + hit::KIND, kind);
        self.set(builder, word::COMMITTED + hit::DISTANCE, distance);
        self.set(builder, word::MOST, distance);
        let flags = self.get(builder, word::FLAGS);
        let is_last = has(builder, flags, flags::FIRST_HIT_ENDS);
        code::when(builder, is_last, |builder| self.terminate(builder));
    }

    /// Makes the triangle candidate the closest hit.
    pub(super) fn commit_triangle(self, builder: &mut Builder) {
        let distance = self.get(builder, word::CANDIDATE + hit::DISTANCE);
        self.commit(builder, TRIANGLE, distance);
    }

    /// Whether a hit on a box at `distance` is closer than the closest.
    pub(super) fn is_closer(self, builder: &mut Builder, distance: Value) -> Value {
        let [least, most] = [word::LEAST, word::MOST].map(|place| self.get(builder, place));
        let is_after = builder.alu(Alu::FLessEqual, &[least, distance]);
        let is_before = builder.alu(Alu::FLessEqual, &[distance, most]);
        code::both(builder, is_after, is_before)
    }

    /// Word `place` of the candidate, or of the closest hit.
    pub(super) fn hit(self, builder: &mut Builder, committed: bool, place: u32) -> Value {
        let first = match committed {
            true => word::COMMITTED,
            false => word::CANDIDATE,
        };
        self.get(builder, first + place)
    }

    pub(super) fn flags(self, builder: &mut Builder) -> Value {
        self.get(builder, word::FLAGS)
    }

    /// The ray's origin, least distance, direction and the closest hit's distance.
    pub(super) fn ray(self, builder: &mut Builder) -> [Value; 8] {
        [0, 1, 2, 3, 4, 5, 6, 7].map(|place| self.get(builder, word::ORIGIN + place))
    }

    /// What is known of the ray and one of its hits.
    pub(super) fn known(self, builder: &mut Builder, committed: bool) -> KnownHit {
        let [leaf, instance] = [hit::LEAF, hit::INSTANCE].map(|place| {
            let [low, high] = [0, 1].map(|half| self.hit(builder, committed, place + half));
            code::join(builder, low, high)
        });
        let ray = self.ray(builder);
        KnownHit {
            leaf,
            instance,
            ray,
            flags: self.flags(builder),
        }
    }
}

fn leave_when(builder: &mut Builder, condition: Value, end: Label) {
    code::when(builder, condition, |builder| {
        builder.branch(end, Vec::new())
    });
}

/// Whether a ray goes through a box between two distances, and where it enters.
fn test_box(
    builder: &mut Builder,
    corners: &[Value],
    (origin, inverse): ([Value; 3], [Value; 3]),
    [least, most]: [Value; 2],
) -> (Value, Value) {
    const ROUNDED_OUTWARDS: f64 = 1.000_000_4;
    let (mut enters, mut leaves) = (least, most);
    let wider = builder.float(ROUNDED_OUTWARDS, Width::W32);
    for axis in 0..3 {
        let [a, b] = [corners[axis], corners[axis + 3]].map(|corner| {
            let far = builder.fsub(corner, origin[axis]);
            builder.fmul(far, inverse[axis])
        });
        let near = builder.alu(Alu::FMin, &[a, b]);
        let far = builder.alu(Alu::FMax, &[a, b]);
        let far = builder.fmul(far, wider);
        enters = builder.alu(Alu::FMax, &[enters, near]);
        leaves = builder.alu(Alu::FMin, &[leaves, far]);
    }
    let is_hit = builder.alu(Alu::FLessEqual, &[enters, leaves]);
    (is_hit, enters)
}

/// Where what shaders ask about a hit is.
#[derive(Debug, Clone, Copy)]
pub(super) struct KnownHit {
    /// The addresses of the leaf and of the instance.
    pub leaf: Value,
    pub instance: Value,
    /// The origin, least distance, direction and distance.
    pub ray: [Value; 8],
    pub flags: Value,
}

impl KnownHit {
    /// Component `component` of `property`, a word; `None` for what only the walk knows.
    pub(super) fn property(
        &self,
        builder: &mut Builder,
        property: HitProperty,
        component: u8,
    ) -> Option<Value> {
        let axis = u32::from(component);
        let number = |builder: &mut Builder, address: Value, at: u32| {
            let place = code::after_known(builder, address, at);
            let word = code::load_word(builder, place);
            let number = builder.integer(leaf::NUMBER);
            builder.alu(Alu::And, &[word, number])
        };
        let word = |builder: &mut Builder, address: Value, at: u32| {
            let place = code::after_known(builder, address, at);
            code::load_word(builder, place)
        };
        let of_matrix = |matrix: u32| matrix + (axis % 3) * 16 + axis / 3 * 4;
        Some(match property {
            HitProperty::InstanceCustomIndex => number(builder, self.instance, instance::CUSTOM),
            HitProperty::ShaderTableOffset => number(builder, self.instance, instance::TABLE),
            HitProperty::InstanceId => word(builder, self.instance, instance::ID),
            HitProperty::GeometryIndex => number(builder, self.leaf, leaf::GEOMETRY),
            HitProperty::PrimitiveIndex => word(builder, self.leaf, leaf::PRIMITIVE),
            HitProperty::ObjectToWorld => {
                word(builder, self.instance, of_matrix(instance::OBJECT_TO_WORLD))
            }
            HitProperty::WorldToObject => {
                word(builder, self.instance, of_matrix(instance::WORLD_TO_OBJECT))
            }
            HitProperty::ObjectRayOrigin | HitProperty::ObjectRayDirection => {
                let is_place = property == HitProperty::ObjectRayOrigin;
                let first = if is_place { 0 } else { 4 };
                let vector = [0, 1, 2].map(|axis: usize| self.ray[first + axis]);
                let matrix = memory::matrix(builder, self.instance);
                memory::transform(builder, &matrix, vector, is_place)[usize::from(component)]
            }
            HitProperty::WorldRayOrigin => self.ray[usize::from(component)],
            HitProperty::WorldRayDirection => self.ray[4 + usize::from(component)],
            HitProperty::LeastDistance => self.ray[3],
            HitProperty::Flags => self.flags,
            HitProperty::Kind
            | HitProperty::Distance
            | HitProperty::Barycentrics
            | HitProperty::FrontFace
            | HitProperty::CandidateOpaque => return None,
        })
    }
}
