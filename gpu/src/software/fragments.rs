//! Fills triangles tile by tile: which samples they cover, what the fragment shader makes of
//! them, and what the targets keep.

use super::entries::{Entries, Known};
use super::host::{Bindings, ShaderHost, Stage};
use super::texture::{read_raw, write_raw};
use super::vertices::{Counts, Flat, PLACE_BITS, Varyings};
use crate::command::{Rectangle, Rendering};
use crate::format::Numbers;
use crate::image::{Aspect, Dimension, ImageView};
use crate::pipeline::{
    BlendOperation, BlendPart, DepthStencil, Factor, MOST_COLOURS, RenderState, StencilSide,
};
use crate::system::Lock;
use crate::texel::{self, Texel};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use eggos_shader_compiler::evaluate::{Component, Group, InputAt, run};
use eggos_shader_compiler::ir::{
    DepthPromise, Interpolation, Kind, Sampling, Shader, Slot, SystemValue, slot,
};
use eggos_shader_compiler::passes::SAMPLE_PLACES;

/// The pixels along a tile's side.
pub(super) const TILE: u32 = 64;
/// How many squares of four pixels are shaded together.
const SQUARES: usize = 16;
const LANES: usize = SQUARES * 4;
const MOST_SAMPLES: usize = 16;
const PIXEL: i64 = 1 << PLACE_BITS;

/// A target that is drawn to: which image, and how its texels are.
pub(super) struct Targets<'a> {
    pub colours: Vec<Option<&'a ImageView>>,
    pub depth: Option<&'a ImageView>,
    pub stencil: Option<&'a ImageView>,
    pub area: Rectangle,
}

impl<'a> Targets<'a> {
    pub(super) fn of(rendering: &'a Rendering) -> Self {
        Self {
            colours: rendering
                .colours
                .iter()
                .map(|target| target.as_ref().map(|target| &target.view))
                .collect(),
            depth: rendering.depth.as_ref().map(|target| &target.view),
            stencil: rendering.stencil.as_ref().map(|target| &target.view),
            area: rendering.area,
        }
    }
}

/// What a draw's fragments need to know before the first of them.
pub(super) struct Parts<'a> {
    pub shader: Option<&'a Shader>,
    pub state: &'a RenderState,
    pub depth_stencil: DepthStencil,
    pub blend_constant: [f32; 4],
    pub sample_mask: u32,
    pub written: [u8; MOST_COLOURS],
    pub varyings: &'a Varyings,
    pub outputs: &'a [u32],
    pub targets: &'a Targets<'a>,
    pub scissors: &'a [Rectangle],
    pub viewport_depths: &'a [[f32; 2]],
    pub bindings: &'a Bindings,
    pub entries: &'a Entries,
    pub atomics: &'a Lock<()>,
    pub counts: Counts,
    pub passed: &'a AtomicU64,
    pub invocations: &'a AtomicU64,
}

/// A draw's fragments.
pub(super) struct Drawing<'a> {
    parts: Parts<'a>,
    tests_early: bool,
    is_by_sample: bool,
}

impl<'a> core::ops::Deref for Drawing<'a> {
    type Target = Parts<'a>;

    fn deref(&self) -> &Parts<'a> {
        &self.parts
    }
}

/// Whether the shader may drop a fragment, or change its depth, or does more than give colours,
/// so that the tests have to wait for it.
fn needs_late_tests(shader: &Shader, alpha_covers: bool) -> bool {
    let changes = |slot: Slot| shader.outputs.iter().any(|one| one.slot == slot);
    let mut has_effects = false;
    shader.body.for_each(&mut |operation| {
        has_effects |= matches!(
            operation.kind,
            Kind::Demote(_)
                | Kind::Write { .. }
                | Kind::Atomic { .. }
                | Kind::WriteImage(..)
                | Kind::AtomicImage { .. }
        );
    });
    has_effects
        || alpha_covers
        || shader.execution.depth != DepthPromise::default()
        || changes(slot::FRAGMENT_DEPTH)
        || changes(slot::FRAGMENT_STENCIL)
        || changes(slot::SAMPLE_MASK)
}

fn asks_for_samples(shader: &Shader) -> bool {
    let mut asks = shader.execution.per_sample;
    asks |= shader
        .inputs
        .iter()
        .any(|input| input.sampling == Sampling::Sample);
    shader.body.for_each(&mut |operation| {
        asks |= matches!(
            operation.kind,
            Kind::System(SystemValue::SampleId | SystemValue::SamplePosition(_))
        );
    });
    asks
}

/// Four pixels of a triangle that wait for the shader.
#[derive(Clone, Copy, Default)]
struct Square {
    x: u32,
    y: u32,
    /// The samples each pixel has covered.
    masks: [u32; 4],
}

/// How much of each corner a place in a triangle has.
#[derive(Clone, Copy, Default)]
struct Weights {
    /// Across the screen, and with the perspective.
    linear: [f32; 3],
    smooth: [f32; 3],
}

fn edges(flat: &Flat, [x, y]: [i64; 2]) -> [i64; 3] {
    let [a, b, c] = flat.places;
    let edge = |from: [i64; 2], to: [i64; 2]| {
        (to[0] - from[0]) * (y - from[1]) - (to[1] - from[1]) * (x - from[0])
    };
    [edge(b, c), edge(c, a), edge(a, b)]
}

/// Whether a place exactly on an edge belongs to the triangle: only on its top and left edges.
fn owns_edges(flat: &Flat) -> [bool; 3] {
    let [a, b, c] = flat.places;
    let owns = |from: [i64; 2], to: [i64; 2]| {
        let [across, down] = [to[0] - from[0], to[1] - from[1]];
        down < 0 || down == 0 && across > 0
    };
    [owns(b, c), owns(c, a), owns(a, b)]
}

fn is_covered(flat: &Flat, owns: [bool; 3], place: [i64; 2]) -> bool {
    edges(flat, place)
        .iter()
        .zip(owns)
        .all(|(&edge, owns)| edge > 0 || edge == 0 && owns)
}

fn weights(flat: &Flat, place: [i64; 2]) -> Weights {
    let own = edges(flat, place).map(|edge| edge as f32 / flat.area as f32);
    let with_w: [f32; 3] = core::array::from_fn(|corner| own[corner] * flat.inverse_w[corner]);
    let whole: f32 = with_w.iter().sum();
    let to_vertices = |own: [f32; 3]| {
        core::array::from_fn(|vertex| (0..3).map(|at| own[at] * flat.weights[at][vertex]).sum())
    };
    Weights {
        linear: to_vertices(own),
        smooth: to_vertices(with_w.map(|own| own / whole)),
    }
}

fn depth_at(flat: &Flat, place: [i64; 2]) -> f32 {
    let own = edges(flat, place).map(|edge| edge as f32 / flat.area as f32);
    (0..3).map(|corner| own[corner] * flat.depths[corner]).sum()
}

impl<'a> Drawing<'a> {
    pub(super) fn new(parts: Parts<'a>) -> Self {
        let samples = parts.state.multisampling.samples.max(1);
        let covers = parts.state.multisampling.alpha_covers;
        let tests_early = parts
            .shader
            .is_none_or(|shader| shader.execution.early_tests || !needs_late_tests(shader, covers));
        let is_by_sample = samples > 1
            && (parts.state.multisampling.shades_samples.is_some()
                || parts.shader.is_some_and(asks_for_samples));
        Self {
            parts,
            tests_early,
            is_by_sample,
        }
    }

    fn samples(&self) -> u32 {
        self.state.multisampling.samples.max(1)
    }

    /// Where a sample is from its pixel's corner, in parts of a pixel.
    fn sample_place(&self, sample: usize) -> [i64; 2] {
        const PARTS: i64 = PIXEL / 16;
        if let Some(places) = self.state.multisampling.places {
            return places[sample].map(|along| i64::from(along) * PARTS);
        }
        let own = SAMPLE_PLACES[self.samples().ilog2().min(4) as usize];
        own[sample].map(|along| i64::from(along) * PARTS)
    }

    /// The pixels a triangle may be drawn on: left, top, right and bottom.
    pub(super) fn bounds(&self, flat: &Flat) -> Option<[u32; 4]> {
        let along = |axis: usize| {
            let own = flat.places.map(|place| place[axis]);
            let least = own.into_iter().min().unwrap_or(0) >> PLACE_BITS;
            let most = own.into_iter().max().unwrap_or(0) >> PLACE_BITS;
            [least, most + 1]
        };
        let [mut left, mut right] = along(0);
        let [mut top, mut bottom] = along(1);
        let scissor = self.scissors.get(flat.viewport).or(self.scissors.first());
        for own in [Some(&self.targets.area), scissor].into_iter().flatten() {
            left = left.max(own.x.into());
            top = top.max(own.y.into());
            right = right.min(i64::from(own.x) + i64::from(own.width));
            bottom = bottom.min(i64::from(own.y) + i64::from(own.height));
        }
        let is_empty = left.max(0) >= right || top.max(0) >= bottom;
        (!is_empty).then(|| {
            [
                left.max(0) as u32,
                top.max(0) as u32,
                right as u32,
                bottom as u32,
            ]
        })
    }

    /// Draws what of `flats` is in the tile whose first pixel is `corner`.
    pub(super) fn fill_tile(&self, corner: [u32; 2], flats: &[&Flat]) {
        let mut known = Known::new(self.entries);
        let samples = self.samples() as usize;
        let mut places = [[0i64; 2]; MOST_SAMPLES];
        for (sample, place) in places[..samples].iter_mut().enumerate() {
            *place = self.sample_place(sample);
        }
        for flat in flats {
            let Some([left, top, right, bottom]) = self.bounds(flat) else {
                continue;
            };
            let [left, top] = [left.max(corner[0]), top.max(corner[1])];
            let [right, bottom] = [right.min(corner[0] + TILE), bottom.min(corner[1] + TILE)];
            let owns = owns_edges(flat);
            let mut waiting = Vec::with_capacity(SQUARES);
            for y in (top & !1..bottom).step_by(2) {
                for x in (left & !1..right).step_by(2) {
                    let mut own = Square {
                        x,
                        y,
                        masks: [0; 4],
                    };
                    for (lane, mask) in own.masks.iter_mut().enumerate() {
                        let [x, y] = [x + lane as u32 % 2, y + lane as u32 / 2];
                        let is_inside = (left..right).contains(&x) && (top..bottom).contains(&y);
                        if is_inside {
                            *mask = self.coverage(flat, owns, [x, y], &places[..samples]);
                        }
                    }
                    if own.masks != [0; 4] {
                        waiting.push(own);
                    }
                    if waiting.len() == SQUARES {
                        self.shade(flat, &mut waiting, &mut known);
                    }
                }
            }
            self.shade(flat, &mut waiting, &mut known);
        }
    }

    /// Which samples of a pixel a triangle covers, and pass the tests where those come first.
    fn coverage(&self, flat: &Flat, owns: [bool; 3], pixel: [u32; 2], places: &[[i64; 2]]) -> u32 {
        let corner = pixel.map(|along| i64::from(along) << PLACE_BITS);
        let mut mask = 0;
        for (sample, place) in places.iter().enumerate() {
            let own = [corner[0] + place[0], corner[1] + place[1]];
            if is_covered(flat, owns, own) {
                mask |= 1 << sample;
            }
        }
        mask &= self.sample_mask;
        if self.tests_early && mask != 0 {
            mask = self.tested(flat, pixel, mask, None, None);
        }
        mask
    }

    fn layer(view: &ImageView, flat: &Flat) -> u32 {
        let layers = match view.image.description.dimension {
            Dimension::Three => view.image.description.level_size(view.first_level)[2],
            _ => view.image.description.layers,
        };
        (view.first_layer + flat.layer).min(layers.saturating_sub(1))
    }

    /// Tests the depth and the stencil of a pixel's samples and changes them; those that pass.
    fn tested(
        &self,
        flat: &Flat,
        pixel: [u32; 2],
        mask: u32,
        own_depth: Option<f32>,
        own_stencil: Option<u32>,
    ) -> u32 {
        let state = &self.depth_stencil;
        let depth_view = self.targets.depth;
        let stencil_view = self.targets.stencil.filter(|_| state.stencil.is_some());
        let corner = pixel.map(|along| i64::from(along) << PLACE_BITS);
        let mut passed = 0;
        for sample in 0..self.samples() {
            if mask >> sample & 1 == 0 {
                continue;
            }
            let place = self.sample_place(sample as usize);
            let depth = own_depth
                .unwrap_or_else(|| depth_at(flat, [corner[0] + place[0], corner[1] + place[1]]));
            let [near, far] = self
                .viewport_depths
                .get(flat.viewport)
                .copied()
                .unwrap_or([0.0, 1.0]);
            let depth = depth.clamp(near.min(far), near.max(far));
            let old_depth = depth_view.map(|view| {
                let layer = Self::layer(view, flat);
                f32::from_bits(read_raw(view, view.first_level, pixel, layer, sample)[0])
            });
            let depth = depth_view.map_or(depth, |view| {
                let mut bytes = [0; 8];
                texel::encode(view.format, [depth.to_bits(), 0, 0, 0], &mut bytes);
                f32::from_bits(texel::decode(view.format, &bytes)[0])
            });
            if let (Some([least, most]), Some(old)) = (state.depth_bounds, old_depth)
                && !(least.get()..=most.get()).contains(&old)
            {
                continue;
            }
            let passes_depth = match (state.depth_compare, old_depth) {
                (Some(compare), Some(old)) => compare.passes(depth, old),
                _ => true,
            };
            let passes_stencil = match (stencil_view, state.stencil) {
                (Some(view), Some(sides)) => {
                    let side = sides[usize::from(!flat.is_front)];
                    let layer = Self::layer(view, flat);
                    self.stencil(
                        view,
                        side,
                        own_stencil,
                        (pixel, layer, sample),
                        passes_depth,
                    )
                }
                _ => true,
            };
            if !passes_depth || !passes_stencil {
                continue;
            }
            passed |= 1 << sample;
            if let Some(view) = depth_view
                && state.writes_depth
                && state.depth_compare.is_some()
            {
                let layer = Self::layer(view, flat);
                write_raw(view, pixel, layer, sample, [depth.to_bits(), 0, 0, 0]);
            }
        }
        self.passed
            .fetch_add(passed.count_ones().into(), Ordering::Relaxed);
        passed
    }

    fn stencil(
        &self,
        view: &ImageView,
        side: StencilSide,
        own: Option<u32>,
        (pixel, layer, sample): ([u32; 2], u32, u32),
        passes_depth: bool,
    ) -> bool {
        let view = &ImageView {
            aspect: Aspect::Stencil,
            ..*view
        };
        let old = read_raw(view, view.first_level, pixel, layer, sample)[0] as u8;
        let reference = own.map_or(side.reference, |own| own as u8);
        let passes = side
            .compare
            .passes(reference & side.read_mask, old & side.read_mask);
        let change = match (passes, passes_depth) {
            (false, _) => side.on_fail,
            (true, false) => side.on_depth_fail,
            (true, true) => side.on_pass,
        };
        let new = change.apply(old, reference);
        let new = old & !side.write_mask | new & side.write_mask;
        if new != old {
            write_raw(view, pixel, layer, sample, [new.into(), 0, 0, 0]);
        }
        passes
    }

    /// Runs the shader for the squares that wait and gives the targets what comes out.
    fn shade(&self, flat: &Flat, waiting: &mut Vec<Square>, known: &mut Known<'_>) {
        if waiting.is_empty() {
            return;
        }
        let Some(shader) = self.shader else {
            waiting.clear();
            return;
        };
        let rounds = if self.is_by_sample { self.samples() } else { 1 };
        for round in 0..rounds {
            let own_mask = if self.is_by_sample {
                1 << round
            } else {
                u32::MAX
            };
            let lanes = waiting.len() * 4;
            let mut helpers = Vec::with_capacity(lanes);
            for (place, square) in waiting.iter().enumerate() {
                for (lane, mask) in square.masks.iter().enumerate() {
                    if mask & own_mask == 0 {
                        helpers.push(place * 4 + lane);
                    }
                }
            }
            if helpers.len() == lanes {
                continue;
            }
            let count = (lanes - helpers.len()) as u64;
            self.invocations.fetch_add(count, Ordering::Relaxed);
            let mut host = ShaderHost {
                bindings: self.bindings,
                known: &mut *known,
                atomics: self.atomics,
                stage: FragmentStage::new(self, flat, waiting, round, own_mask),
            };
            let _ = run(shader, Group::of(lanes), &helpers, &mut host);
            let done = host.stage.done;
            for (lane, own) in done.iter().take(lanes).enumerate() {
                let square = &waiting[lane / 4];
                let mask = square.masks[lane % 4] & own_mask;
                if mask != 0 && !own.is_demoted {
                    let pixel = [square.x + lane as u32 % 2, square.y + lane as u32 % 4 / 2];
                    self.finish(flat, pixel, mask, own);
                }
            }
        }
        waiting.clear();
    }

    /// Tests a pixel where that comes last, and writes its colours.
    fn finish(&self, flat: &Flat, pixel: [u32; 2], mut mask: u32, own: &Done) {
        if let Some(written) = own.sample_mask {
            mask &= written;
        }
        if self.state.multisampling.alpha_covers {
            let alpha = f32::from_bits(own.colours[0][3]).clamp(0.0, 1.0);
            let covered = (alpha * self.samples() as f32 + 0.5) as u32;
            mask &= (1 << covered) - 1;
        }
        if !self.tests_early && mask != 0 {
            mask = self.tested(flat, pixel, mask, own.depth, own.stencil);
        }
        if mask == 0 {
            return;
        }
        for (number, view) in self.targets.colours.iter().enumerate() {
            let (Some(view), Some(Some(target))) = (view, self.state.targets.get(number)) else {
                continue;
            };
            let written = target.written & self.written[number];
            if written == 0 {
                continue;
            }
            let mut colour = own.colours[number];
            if number == 0 && self.state.multisampling.alpha_becomes_one {
                colour[3] = 1f32.to_bits();
            }
            let layer = Self::layer(view, flat);
            for sample in 0..self.samples() {
                if mask >> sample & 1 == 0 {
                    continue;
                }
                let needs_old =
                    written != 0xF || target.blend.is_some() || self.state.logic.is_some();
                let old = match needs_old {
                    true => read_raw(view, view.first_level, pixel, layer, sample),
                    false => [0; 4],
                };
                let new = match (self.state.logic, target.blend) {
                    (Some(logic), _) => {
                        combined(view, colour, old, |new, old| logic.apply(new, old))
                    }
                    (None, Some(blend)) if !view.format.is_whole() => {
                        self.blended(view, blend, [colour, own.second, old])
                    }
                    _ => colour,
                };
                let kept = [0, 1, 2, 3].map(|channel: usize| match written >> channel & 1 {
                    0 => old[channel],
                    _ => new[channel],
                });
                write_raw(view, pixel, layer, sample, kept);
            }
        }
    }

    fn blended(
        &self,
        view: &ImageView,
        [colour, alpha]: [BlendPart; 2],
        numbers: [Texel; 3],
    ) -> Texel {
        let is_fixed = matches!(view.format.layout().numbers, Numbers::Unorm | Numbers::Srgb);
        let [source, second, target] = numbers.map(|own| own.map(f32::from_bits));
        let limit = |own: [f32; 4]| match is_fixed {
            true => own.map(|channel| channel.clamp(0.0, 1.0)),
            false => own,
        };
        let [source, second, constant] = [source, second, self.blend_constant].map(limit);
        let factor = |factor: Factor, channel: usize| match factor {
            Factor::Zero => 0.0,
            Factor::One => 1.0,
            Factor::SourceColour => source[channel],
            Factor::OneMinusSourceColour => 1.0 - source[channel],
            Factor::TargetColour => target[channel],
            Factor::OneMinusTargetColour => 1.0 - target[channel],
            Factor::SourceAlpha => source[3],
            Factor::OneMinusSourceAlpha => 1.0 - source[3],
            Factor::TargetAlpha => target[3],
            Factor::OneMinusTargetAlpha => 1.0 - target[3],
            Factor::Constant => constant[channel],
            Factor::OneMinusConstant => 1.0 - constant[channel],
            Factor::ConstantAlpha => constant[3],
            Factor::OneMinusConstantAlpha => 1.0 - constant[3],
            Factor::SourceAlphaSaturated if channel == 3 => 1.0,
            Factor::SourceAlphaSaturated => source[3].min(1.0 - target[3]),
            Factor::SecondColour => second[channel],
            Factor::OneMinusSecondColour => 1.0 - second[channel],
            Factor::SecondAlpha => second[3],
            Factor::OneMinusSecondAlpha => 1.0 - second[3],
        };
        [0, 1, 2, 3].map(|channel: usize| {
            let part = if channel == 3 { alpha } else { colour };
            let from = source[channel] * factor(part.source, channel);
            let to = target[channel] * factor(part.target, channel);
            let own = match part.operation {
                BlendOperation::Add => from + to,
                BlendOperation::Subtract => from - to,
                BlendOperation::SubtractFromTarget => to - from,
                BlendOperation::Least => source[channel].min(target[channel]),
                BlendOperation::Most => source[channel].max(target[channel]),
            };
            own.to_bits()
        })
    }
}

/// Has the bits of a format's texel changed by those of another.
fn combined(view: &ImageView, new: Texel, old: Texel, apply: impl Fn(u32, u32) -> u32) -> Texel {
    let size = view.format.bytes() as usize;
    let [mut own, mut there] = [[0; 16]; 2];
    texel::encode(view.format, new, &mut own);
    texel::encode(view.format, old, &mut there);
    for (own, there) in own[..size].iter_mut().zip(there) {
        *own = apply((*own).into(), there.into()) as u8;
    }
    texel::decode(view.format, &own[..size])
}

/// What a fragment gave.
#[derive(Clone, Copy, Default)]
struct Done {
    colours: [Texel; MOST_COLOURS],
    second: Texel,
    depth: Option<f32>,
    stencil: Option<u32>,
    sample_mask: Option<u32>,
    is_demoted: bool,
}

struct FragmentStage<'a> {
    drawing: &'a Drawing<'a>,
    flat: &'a Flat,
    squares: &'a [Square],
    sample: u32,
    own_mask: u32,
    /// The weights at each pixel's usual place.
    weights: [Weights; LANES],
    done: [Done; LANES],
}

impl<'a> FragmentStage<'a> {
    fn new(
        drawing: &'a Drawing<'a>,
        flat: &'a Flat,
        squares: &'a [Square],
        sample: u32,
        own_mask: u32,
    ) -> Self {
        let mut stage = Self {
            drawing,
            flat,
            squares,
            sample,
            own_mask,
            weights: [Weights::default(); LANES],
            done: [Done::default(); LANES],
        };
        for lane in 0..squares.len() * 4 {
            stage.weights[lane] = weights(flat, stage.place(lane));
        }
        stage
    }

    fn pixel(&self, lane: usize) -> [u32; 2] {
        let square = &self.squares[lane / 4];
        [square.x + lane as u32 % 2, square.y + lane as u32 % 4 / 2]
    }

    fn at(&self, lane: usize, [x, y]: [i64; 2]) -> [i64; 2] {
        let [column, row] = self.pixel(lane).map(|along| i64::from(along) << PLACE_BITS);
        [column + x, row + y]
    }

    /// Where a pixel is looked at: its middle, or the sample that is shaded.
    fn place(&self, lane: usize) -> [i64; 2] {
        let within = match self.drawing.is_by_sample {
            true => self.drawing.sample_place(self.sample as usize),
            false => [PIXEL / 2; 2],
        };
        self.at(lane, within)
    }

    /// The middle where that is covered, or else the first sample that is.
    fn centroid(&self, lane: usize) -> [i64; 2] {
        let mask = self.squares[lane / 4].masks[lane % 4];
        let all = u32::MAX >> (32 - self.drawing.samples());
        if self.drawing.is_by_sample || mask == 0 || mask & all == all {
            return self.place(lane);
        }
        let within = self.drawing.sample_place(mask.trailing_zeros() as usize);
        self.at(lane, within)
    }
}

impl Stage for FragmentStage<'_> {
    fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
        let place = self.place(lane);
        let along = |axis: usize| place[axis] as f32 / PIXEL as f32;
        let own = &self.weights[lane];
        let bits = match value {
            SystemValue::FragmentCoordinate(axis @ (0 | 1)) => along(axis.into()).to_bits(),
            SystemValue::FragmentCoordinate(2) => depth_at(self.flat, place).to_bits(),
            SystemValue::FragmentCoordinate(_) => {
                let edges = edges(self.flat, place).map(|edge| edge as f32 / self.flat.area as f32);
                let own: f32 = (0..3).map(|at| edges[at] * self.flat.inverse_w[at]).sum();
                own.to_bits()
            }
            SystemValue::PointCoordinate(axis) => {
                let axis = usize::from(axis % 2);
                let own = self
                    .flat
                    .point
                    .map_or(0.0, |(corner, size)| (along(axis) - corner[axis]) / size);
                own.to_bits()
            }
            SystemValue::FrontFacing => u32::from(self.flat.is_front),
            SystemValue::SampleId => self.sample,
            SystemValue::SamplePosition(axis) => {
                let own = self.drawing.sample_place(self.sample as usize)[usize::from(axis % 2)];
                (own as f32 / PIXEL as f32).to_bits()
            }
            SystemValue::SampleMaskIn => self.squares[lane / 4].masks[lane % 4] & self.own_mask,
            SystemValue::PrimitiveId => self.flat.number,
            SystemValue::AttachmentLayer => self.flat.layer,
            SystemValue::ViewIndex => self.drawing.counts.view,
            SystemValue::Barycentric(axis) => own.smooth[usize::from(axis % 3)].to_bits(),
            SystemValue::BarycentricLinear(axis) => own.linear[usize::from(axis % 3)].to_bits(),
            _ => 0,
        };
        u64::from(bits)
    }

    fn input(&mut self, lane: usize, from: Component, at: InputAt) -> u64 {
        let drawing = self.drawing;
        let Some(place) = drawing.varyings.place(from.slot, from.component) else {
            return match from.slot {
                slot::PRIMITIVE_ID => self.flat.number.into(),
                slot::LAYER => self.flat.layer.into(),
                slot::VIEWPORT => self.flat.viewport as u64,
                _ => 0,
            };
        };
        let word = |vertex: usize| drawing.outputs[vertex + place];
        if let Some(vertex) = from.vertex {
            return word(self.flat.vertices[vertex as usize % 3]).into();
        }
        let input = drawing.shader.and_then(|shader| {
            shader.inputs.iter().find(|input| {
                (input.slot..input.slot + input.slots.max(1)).contains(&from.slot)
                    && input.components >> from.component & 1 != 0
            })
        });
        let (interpolation, sampling) = input.map_or(
            (Interpolation::Smooth, Sampling::Centre),
            |input| match input.float {
                true => (input.interpolation, input.sampling),
                false => (Interpolation::Flat, input.sampling),
            },
        );
        if interpolation == Interpolation::Flat {
            return word(self.flat.provoking).into();
        }
        let own = match (at, sampling) {
            (InputAt::Declared, Sampling::Centre | Sampling::Sample) => self.weights[lane],
            (InputAt::Declared, Sampling::Centroid) | (InputAt::Centroid, _) => {
                weights(self.flat, self.centroid(lane))
            }
            (InputAt::Sample(sample), _) => {
                let last = drawing.samples() - 1;
                let within = drawing.sample_place(sample.min(last) as usize);
                weights(self.flat, self.at(lane, within))
            }
            (InputAt::Offset(x, y), _) => {
                let within = [x, y].map(|along| ((along + 0.5) * PIXEL as f32) as i64);
                weights(self.flat, self.at(lane, within))
            }
        };
        let own = match interpolation {
            Interpolation::Linear => own.linear,
            _ => own.smooth,
        };
        let sum: f32 = (0..3)
            .map(|at| own[at] * f32::from_bits(word(self.flat.vertices[at])))
            .sum();
        sum.to_bits().into()
    }

    fn output(&mut self, lane: usize, from: Component) -> u64 {
        let own = &self.done[lane];
        let component = usize::from(from.component % 4);
        let word = match from.slot {
            slot::SECOND_COLOUR => own.second[component],
            slot if usize::from(slot) < MOST_COLOURS => own.colours[usize::from(slot)][component],
            _ => 0,
        };
        word.into()
    }

    fn set_output(&mut self, lane: usize, to: Component, bits: u64) {
        let own = &mut self.done[lane];
        let component = usize::from(to.component % 4);
        let word = bits as u32;
        match to.slot {
            slot::FRAGMENT_DEPTH => own.depth = Some(f32::from_bits(word)),
            slot::FRAGMENT_STENCIL => own.stencil = Some(word),
            slot::SAMPLE_MASK => own.sample_mask = Some(word),
            slot::SECOND_COLOUR => own.second[component] = word,
            slot if usize::from(slot) < MOST_COLOURS => {
                own.colours[usize::from(slot)][component] = word;
            }
            _ => {}
        }
    }

    fn demoted(&mut self, lane: usize) {
        self.done[lane].is_demoted = true;
    }
}
