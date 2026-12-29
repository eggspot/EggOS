//! Draws, and the state around them.

use super::encoder::{DrawNumbers, Encoder, Mode, ScratchStage};
use super::entries::{Reader, image_words, no_target_words};
use super::formats::depth_code;
use super::layout::{Tile, plane_of};
use super::pipelines::{RenderNative, blend_words, provoking};
use super::room::CONSTANTS_KB;
use super::words::{Predicate as Test, code, flush, halves, register};
use crate::bound::{MOST_VIEWPORTS, overlap};
use crate::command::{Draw, DrawCount, IndexKind, Rectangle, Rendering, Target, Viewport};
use crate::driver::GpuError;
use crate::image::Compare;
use crate::pipeline::{Cull, DepthStencil, Dynamic, Fill, StencilChange};
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_shader_compiler::geometry::Assembly;
use eggos_shader_compiler::intel::{Generation, UserData};

const MOST_BUFFERS: usize = 32;
const MOST_TARGETS: usize = 8;

const fn compare_code(compare: Compare) -> u32 {
    match compare {
        Compare::Always => 0,
        Compare::Never => 1,
        Compare::Less => 2,
        Compare::Equal => 3,
        Compare::LessOrEqual => 4,
        Compare::Greater => 5,
        Compare::NotEqual => 6,
        Compare::GreaterOrEqual => 7,
    }
}

const fn change_code(change: StencilChange) -> u32 {
    match change {
        StencilChange::Keep => 0,
        StencilChange::Zero => 1,
        StencilChange::Replace => 2,
        StencilChange::IncreaseToMost => 3,
        StencilChange::DecreaseToZero => 4,
        StencilChange::Increase => 5,
        StencilChange::Decrease => 6,
        StencilChange::Invert => 7,
    }
}

const fn shape_code(topology: Assembly) -> u32 {
    match topology {
        Assembly::Points | Assembly::Patches(_) => 1,
        Assembly::Lines => 2,
        Assembly::LineStrip => 3,
        Assembly::Triangles => 4,
        Assembly::TriangleStrip => 5,
        Assembly::TriangleFan => 6,
        Assembly::Quads => 7,
        Assembly::QuadStrip => 8,
        Assembly::LinesAdjacency => 9,
        Assembly::LineStripAdjacency => 10,
        Assembly::TrianglesAdjacency => 11,
        Assembly::TriangleStripAdjacency => 12,
        Assembly::LineLoop => 16,
    }
}

const fn draws_lines(topology: Assembly) -> bool {
    matches!(
        topology,
        Assembly::Lines
            | Assembly::LineStrip
            | Assembly::LineLoop
            | Assembly::LinesAdjacency
            | Assembly::LineStripAdjacency
    )
}

/// The places of samples in a pixel, in sixteenths across and down, as every API has them.
mod usual {
    pub(super) const ONE: [[u8; 2]; 1] = [[8, 8]];
    pub(super) const TWO: [[u8; 2]; 2] = [[12, 12], [4, 4]];
    pub(super) const FOUR: [[u8; 2]; 4] = [[6, 2], [14, 6], [2, 10], [10, 14]];
    pub(super) const EIGHT: [[u8; 2]; 8] = [
        [9, 5],
        [7, 11],
        [13, 9],
        [5, 3],
        [3, 13],
        [1, 7],
        [11, 15],
        [15, 1],
    ];
    pub(super) const SIXTEEN: [[u8; 2]; 16] = [
        [9, 9],
        [7, 5],
        [5, 10],
        [12, 7],
        [3, 6],
        [10, 13],
        [13, 11],
        [11, 3],
        [6, 14],
        [8, 1],
        [4, 2],
        [2, 12],
        [0, 8],
        [15, 4],
        [14, 15],
        [1, 0],
    ];
}

/// The places for every count of samples, with the program's own for one of them.
fn sample_places(samples: u32, chosen: Option<&[[u8; 2]; 16]>) -> [u32; 8] {
    let pick = |count: u32, place: usize, usual: [u8; 2]| match chosen {
        Some(chosen) if samples == count => chosen[place].map(|side| side.min(15)),
        _ => usual,
    };
    let four = |places: [[u8; 2]; 4]| {
        places.iter().rev().fold(0, |all, [x, y]| {
            all << 8 | u32::from(*x) << 4 | u32::from(*y)
        })
    };
    let sixteen: [[u8; 2]; 16] = core::array::from_fn(|own| pick(16, own, usual::SIXTEEN[own]));
    let eight: [[u8; 2]; 8] = core::array::from_fn(|own| pick(8, own, usual::EIGHT[own]));
    let of_sixteen = |first: usize| four(core::array::from_fn(|own| sixteen[first + own]));
    let of_eight = |first: usize| four(core::array::from_fn(|own| eight[first + own]));
    [
        of_sixteen(0),
        of_sixteen(4),
        of_sixteen(8),
        of_sixteen(12),
        of_eight(4),
        of_eight(0),
        four(core::array::from_fn(|own| pick(4, own, usual::FOUR[own]))),
        four([
            pick(2, 0, usual::TWO[0]),
            pick(2, 1, usual::TWO[1]),
            pick(1, 0, usual::ONE[0]),
            [0; 2],
        ]),
    ]
}

/// What a draw needs of the numbers of a target's image.
struct TargetPlace {
    /// Across and down, less one.
    size: [u32; 2],
    level: u32,
    first: u32,
    layers: u32,
}

impl TargetPlace {
    fn of(target: &Target, layers: u32) -> Self {
        let view = &target.view;
        let [across, down, _] = view.image.description.level_size(0);
        let all = view.layers.max(1).min(layers.max(1));
        Self {
            size: [across - 1, down - 1],
            level: view.first_level,
            first: view.first_layer,
            layers: all - 1,
        }
    }
}

impl Encoder<'_> {
    /// Turns off what no draw uses, and sets what no command changes.
    pub(super) fn start_drawing(&mut self) -> Result<(), GpuError> {
        use Generation::{Gfx11, Gfx12, Gfx12Half, Xe2, Xe3};
        const KEEPS_FRACTIONS: u32 = 1 << 4;
        const AVOIDS_STALE_SAMPLES: u32 = 1 << 9;
        const LOADS_AT_ONCE: u32 = 1 << 12;
        const WHOLE_ADDRESSES: u32 = 1 << 4;
        const GATHERS_AT_ONCE: u32 = 1 << 7;
        let generation = self.generation();
        let is_nine = generation < Gfx11;
        let kind = self.driver.kinds.usual();
        let words = &mut self.words;
        if is_nine {
            words.set_bits(register::CACHE_MODE, KEEPS_FRACTIONS | AVOIDS_STALE_SAMPLES);
            words.set_bits(register::SLICE_MODE, LOADS_AT_ONCE);
            words.set_bits(register::CONSTANTS_MODE, WHOLE_ADDRESSES | GATHERS_AT_ONCE);
        } else {
            words.set_bits(register::CONSTANTS_MODE, WHOLE_ADDRESSES);
        }
        if generation == Gfx11 {
            const NEEDS_NO_HEADER: u32 = 1 << 5;
            const EXACT_OFFSETS: u32 = 1 << 1;
            words.set_bits(register::SAMPLER_MODE, NEEDS_NO_HEADER);
            words.set_bits(register::TEXEL_OFFSET_MODE, EXACT_OFFSETS);
        }
        words.list.push(code::VERTEX_FETCH_COUNTS << 16 | 1);
        words.command(code::SMOOTH_LINES, &[0; 2]);
        words.command(code::DRAWING_RECTANGLE, &[0, u32::MAX, 0]);
        words.command(code::COLOUR_KEY, &[0]);
        let nothing = [0; 10];
        let is_half = generation >= Gfx12Half;
        words.command(code::DEPTH_OPERATION, &nothing[..4 + usize::from(is_half)]);
        let hull = if generation >= Xe2 { 7 } else { 8 };
        words.command(code::HULL_SHADER, &nothing[..hull]);
        let tessellation = if generation >= Gfx12 { 4 } else { 3 };
        words.command(code::TESSELLATION, &nothing[..tessellation]);
        words.command(code::DOMAIN_SHADER, &nothing);
        words.command(code::GEOMETRY_SHADER, &nothing[..9]);
        let others = [
            code::HULL_CONSTANTS,
            code::DOMAIN_CONSTANTS,
            code::GEOMETRY_CONSTANTS,
        ];
        for (place, constants) in (1..).zip(others) {
            words.command_with(constants, kind << 8, &nothing);
            words.command(code::VERTEX_BINDINGS + place, &[0]);
        }
        const HALF: u32 = CONSTANTS_KB / 2;
        words.command(code::VERTEX_CONSTANT_ROOM, &[HALF]);
        for place in 1..4 {
            words.command(code::VERTEX_CONSTANT_ROOM + place, &[0]);
        }
        if !is_half {
            words.command(code::VERTEX_CONSTANT_ROOM + 4, &[HALF | HALF << 16]);
        }
        if matches!(generation, Gfx11 | Gfx12) {
            words.command(code::BINDING_POOL, &[kind, 0, 0]);
        }
        if generation >= Gfx12 {
            words.command(code::REPLICATION, &nothing[..5]);
        }
        if is_half {
            words.command(code::MESH_CONTROL, &[0; 2]);
            words.command(code::TASK_CONTROL, &[0; 2]);
        }
        match generation {
            Gfx11 => words.command(code::COARSE_PIXELS, &nothing[..8]),
            Gfx12 | Gfx12Half | Xe2 => {
                let none = self.memory.put_words(&[0; 8 * MOST_VIEWPORTS])?;
                let place = Self::near(none);
                self.words.command(code::COARSE_PIXELS, &[place]);
            }
            Xe3 => {
                const NOT_BY_STATE: u32 = 1 << 31;
                words.command(code::COARSE_PIXEL_SIZE, &[NOT_BY_STATE]);
            }
            _ => {}
        }
        Ok(())
    }

    /// Points the GPU at the targets of a pass.
    pub(super) fn write_targets(&mut self, rendering: &Rendering) -> Result<(), GpuError> {
        const STATE_BYTES: u64 = 64;
        self.select(Mode::Drawing);
        self.words.flush(flush::DEPTH_WAITS);
        let written = flush::DEPTH | flush::TARGETS | flush::FRAGMENTS_DONE;
        self.words.flush(written);
        self.words.flush(flush::DEPTH_WAITS);
        let (piece, start) = self.pass_room()?;
        let area = &rendering.area;
        let far = |start: i32, size: u32| start.max(0) as u32 + size;
        let size = [far(area.x, area.width), far(area.y, area.height)];
        let size = size.map(|side| side.clamp(1, 16384));
        let nothing = no_target_words(size, rendering.layers);
        let mut names = [0; MOST_TARGETS];
        for (place, name) in names.iter_mut().enumerate() {
            let at = start + STATE_BYTES * (place as u64 + 1);
            let target = rendering.colours.get(place).and_then(Option::as_ref);
            let words = match target {
                Some(target) => {
                    let mut view = target.view;
                    view.layers = view.layers.min(rendering.layers.max(1));
                    let generation = self.generation();
                    image_words(&view, Reader::Target, generation, self.driver.kinds)
                        .ok_or(GpuError::Unsupported("a target's format"))?
                }
                None => nothing,
            };
            self.kept[piece].write_words(at, &words);
            *name = at as u32;
        }
        self.kept[piece].write_words(start, &names);
        self.targets = start as u32;
        self.write_depth(rendering);
        self.words.command(code::VERTEX_BINDINGS, &[0]);
        self.words.command(code::FRAGMENT_BINDINGS, &[self.targets]);
        Ok(())
    }

    fn write_depth(&mut self, rendering: &Rendering) {
        const TWO: u32 = 1 << 29;
        const NOTHING: u32 = 7 << 29;
        const WRITES: u32 = 1 << 28;
        const NO_SHARED_TILE: u32 = 15 << 26;
        const FLOAT: u32 = 1;
        let generation = self.generation();
        let is_twelve = generation >= Generation::Gfx12;
        let is_half = generation >= Generation::Gfx12Half;
        let kind = self.driver.kinds.usual();
        let depth = rendering.depth.as_ref();
        let stencil = rendering.stencil.as_ref();
        let code_of = |target: &Target| depth_code(target.view.image.description.format);
        let format = depth.and_then(code_of);
        let place = depth
            .or(stencil)
            .map(|target| TargetPlace::of(target, rendering.layers));
        let tiles = |tile: Tile| match (is_half, tile) {
            (false, _) => NO_SHARED_TILE,
            (true, Tile::SixtyFour) => 1 << 30 | NO_SHARED_TILE,
            (true, _) => 3 << 30 | NO_SHARED_TILE,
        };
        let mut words = [0; 9];
        if let Some(own) = &place {
            let [across, down] = own.size;
            let float_shift = if is_twelve { 24 } else { 18 };
            words[0] = TWO | format.unwrap_or(FLOAT) << float_shift;
            words[4] = kind;
            if is_twelve {
                words[3] = across << 1 | down << 17;
                words[4] |= own.first << 8 | own.layers << 20;
                words[6] = own.level << 16 | own.layers << 21;
            } else {
                words[3] = own.level | across << 4 | down << 18;
                words[4] |= own.first << 10 | own.layers << 21;
                words[6] = own.layers << 21;
            }
            words[5] = tiles(Tile::Four);
        } else {
            words[0] = NOTHING | FLOAT << if is_twelve { 24 } else { 18 };
            words[4] = kind;
        }
        if let (Some(target), Some(_)) = (depth, format) {
            let plane = plane_of(&target.view.image.layout, false);
            words[0] |= WRITES | (plane.row_bytes - 1);
            [words[1], words[2]] = halves(target.view.image.address);
            words[5] = tiles(plane.tile);
            words[6] |= plane.layer_rows >> 2;
        } else if is_twelve {
            words[0] = NOTHING | FLOAT << 24;
        }
        if stencil.is_some() && !is_twelve {
            const WRITES_STENCIL: u32 = 1 << 27;
            words[0] |= WRITES_STENCIL;
        }
        let length = if generation == Generation::Gfx12Half {
            9
        } else {
            7
        };
        self.words.command(code::DEPTH_BUFFER, &words[..length]);
        self.words
            .command(code::DEPTH_HIERARCHY, &[kind << 25, 0, 0, 0]);
        self.write_stencil(stencil, rendering.layers, tiles);
        if generation < Generation::Xe2 {
            self.words.command(code::CLEAR_VALUES, &[0, 1]);
        }
    }

    fn write_stencil(
        &mut self,
        stencil: Option<&Target>,
        layers: u32,
        tiles: impl Fn(Tile) -> u32,
    ) {
        let kind = self.driver.kinds.usual();
        let is_twelve = self.generation() >= Generation::Gfx12;
        let Some(target) = stencil else {
            match is_twelve {
                true => {
                    const NOTHING: u32 = 7 << 29;
                    let body = [NOTHING, 0, 0, 0, kind, 0, 0];
                    self.words.command(code::STENCIL_BUFFER, &body);
                }
                false => {
                    let body = [kind << 22, 0, 0, 0];
                    self.words.command(code::STENCIL_BUFFER, &body);
                }
            }
            return;
        };
        let plane = plane_of(&target.view.image.layout, true);
        let [low, high] = halves(target.view.image.address + plane.starts_at);
        let rows = plane.layer_rows >> 2;
        if !is_twelve {
            const IS_THERE: u32 = 1 << 31;
            let first = plane.row_bytes - 1 | kind << 22 | IS_THERE;
            self.words
                .command(code::STENCIL_BUFFER, &[first, low, high, rows]);
            return;
        }
        const TWO: u32 = 1 << 29;
        const WRITES: u32 = 1 << 28;
        let own = TargetPlace::of(target, layers);
        let [across, down] = own.size;
        let body = [
            plane.row_bytes - 1 | WRITES | TWO,
            low,
            high,
            across << 1 | down << 17,
            kind | own.first << 8 | own.layers << 20,
            tiles(plane.tile),
            rows | own.level << 16 | own.layers << 21,
        ];
        self.words.command(code::STENCIL_BUFFER, &body);
    }

    fn write_view(&mut self, native: &RenderNative) -> Result<(), GpuError> {
        const FARTHEST: f32 = 16384.0;
        let area = self.bound.rendering.as_ref().map_or(
            Rectangle {
                x: 0,
                y: 0,
                width: 16384,
                height: 16384,
            },
            |rendering| rendering.area,
        );
        let raster = &native.state.raster;
        let none = Viewport {
            width: 1.0,
            height: 1.0,
            far: 1.0,
            ..Viewport::default()
        };
        let count = match native.vertex_facts.has_viewport {
            true => self.bound.viewports.len().clamp(1, MOST_VIEWPORTS),
            false => 1,
        };
        let middle = [
            area.x as f32 + area.width as f32 / 2.0,
            area.y as f32 + area.height as f32 / 2.0,
        ];
        let (mut views, mut ranges, mut scissors) = (Vec::new(), Vec::new(), Vec::new());
        for number in 0..count {
            let own = self.bound.viewports.get(number).copied().unwrap_or(none);
            let scale = [own.width / 2.0, own.height / 2.0];
            let centre = [own.x + scale[0], own.y + scale[1]];
            let (deep, start) = match raster.has_negative_depth {
                true => ((own.far - own.near) / 2.0, (own.far + own.near) / 2.0),
                false => (own.far - own.near, own.near),
            };
            let ends = |axis: usize| {
                let size = scale[axis].abs().max(0.5).copysign(scale[axis]);
                let [one, other] =
                    [-FARTHEST, FARTHEST].map(|far| (middle[axis] + far - centre[axis]) / size);
                [one.min(other), one.max(other)]
            };
            let sides = |axis: usize| {
                let size = scale[axis].abs();
                [centre[axis] - size, centre[axis] + size - 1.0]
            };
            let ([left, right], [top, bottom]) = (ends(0), ends(1));
            let ([first_x, last_x], [first_y, last_y]) = (sides(0), sides(1));
            let words = [
                scale[0], scale[1], deep, centre[0], centre[1], start, 0.0, 0.0, left, right, top,
                bottom, first_x, last_x, first_y, last_y,
            ];
            views.extend(words.map(f32::to_bits));
            let range = [own.near.min(own.far), own.near.max(own.far)];
            ranges.extend(range.map(f32::to_bits));
            let scissor = self.bound.scissors.get(number).copied().unwrap_or(area);
            scissors.extend(match overlap(area, scissor) {
                Some([left, top, right, bottom]) => {
                    [left | top << 16, right - 1 | (bottom - 1) << 16]
                }
                None => [1 | 1 << 16, 0],
            });
        }
        for (command, words) in [
            (code::VIEWPORTS, &views),
            (code::DEPTH_RANGES, &ranges),
            (code::SCISSORS, &scissors),
        ] {
            let place = Self::near(self.memory.put_words(words)?);
            self.words.command(command, &[place]);
        }
        Ok(())
    }

    /// Divides the room between stages, all of it for vertices.
    fn write_room(&mut self, native: &RenderNative) {
        const START_BYTES: u32 = 8 << 10;
        const FIRST: u32 = CONSTANTS_KB / 8;
        let units = native.vertex_units.max(1);
        if self.vertex_room.is_some_and(|(own, _)| own == units) {
            return;
        }
        let count = self.driver.cache.vertices(self.shares.vertex_kb, units);
        self.vertex_room = Some((units, count));
        self.bound.is_state_changed = true;
        let after = FIRST + (count * units * 64).div_ceil(START_BYTES);
        for stage in 0..4 {
            let (units, start, count) = match stage {
                0 => (units, FIRST, count),
                _ => (1, after, 0),
            };
            match self.generation() >= Generation::Gfx12 {
                true => {
                    let body = [units - 1 | start << 10 | start << 21, count | count << 16];
                    self.words
                        .command(code::VERTEX_ROOM_BY_SLICE + stage, &body);
                }
                false => {
                    let body = [count | (units - 1) << 16 | start << 25];
                    self.words.command(code::VERTEX_ROOM + stage, &body);
                }
            }
        }
    }

    fn write_state(&mut self, native: &RenderNative) -> Result<(), GpuError> {
        const COUNTS: u32 = 1 << 10;
        let own = self.bound.state;
        let raster = &native.state.raster;
        let samples = &native.state.multisampling;
        let count = samples.samples.max(1);
        let generation = self.generation();
        let is_twelve = generation >= Generation::Gfx12;
        let facts = &native.vertex_facts;
        let [triangles, lines, fans, odd] = provoking(raster, generation);

        let few = if generation >= Generation::Xe2 {
            384
        } else {
            192
        };
        let is_short = self.vertex_room.is_some_and(|(_, count)| count < few);
        const BY_PRIMITIVE: u32 = 1 << 29;
        let hands_back = if is_twelve && is_short {
            BY_PRIMITIVE
        } else {
            0
        };
        const TRANSFORMS: u32 = 1 << 1;
        const POINT_OF_ONE: u32 = 8;
        const POINT_BY_STATE: u32 = 1 << 11;
        const EXACT_DISTANCE: u32 = 1 << 14;
        let width = ((own.line_width * 128.0) as u32).clamp(1, 0x3_FFFF);
        let point = match facts.has_point_size {
            true => 0,
            false => POINT_BY_STATE,
        };
        self.words.command(
            code::SETUP,
            &[
                TRANSFORMS | COUNTS | width << 12,
                hands_back,
                POINT_OF_ONE
                    | point
                    | EXACT_DISTANCE
                    | odd << 23
                    | fans << 25
                    | lines << 27
                    | triangles << 29,
            ],
        );

        const CULLS_EARLY: u32 = 1 << 18;
        const HAS_GUARD_BAND: u32 = 1 << 26;
        const CLIPS: u32 = 1 << 31;
        const POINT_SIZES: u32 = 2047 << 6 | 1 << 17;
        let has_lines = draws_lines(own.topology) || own.fill == Fill::Lines;
        let has_points = own.topology == Assembly::Points || own.fill == Fill::Points;
        let is_area = !has_lines && !has_points;
        let ways = native.fragment_facts().map_or(0, |facts| facts.ways);
        let most_viewport = match facts.has_viewport {
            true => self.bound.viewports.len().clamp(1, MOST_VIEWPORTS) as u32 - 1,
            false => 0,
        };
        self.words.command(
            code::CLIP,
            &[
                COUNTS | CULLS_EARLY,
                fans | lines << 2
                    | triangles << 4
                    | odd << 6
                    | u32::from(ways >> 3 != 0) << 8
                    | HAS_GUARD_BAND
                    | u32::from(is_area) << 28
                    | u32::from(!raster.has_negative_depth) << 30
                    | CLIPS,
                most_viewport | u32::from(!facts.has_layer) << 5 | POINT_SIZES,
            ],
        );
        self.write_raster(native, has_lines);

        self.words.command(code::MULTISAMPLE, &[count.ilog2() << 1]);
        let places = sample_places(count, samples.places.as_ref());
        self.words.command(code::SAMPLE_PLACES, &places);
        self.words
            .command(code::SAMPLE_MASK, &[own.sample_mask & 0xFFFF]);
        self.write_depth_state(&own.depth_stencil);

        const IS_THERE: u32 = 1;
        let (first, blending) = blend_words(&native.state, own.written);
        let blending = Self::near(self.memory.put_words(&blending)?);
        self.words.command(code::BLENDING, &[blending | IS_THERE]);
        self.words.command(code::FRAGMENT_BLENDING, &[first]);
        let [red, green, blue, alpha] = own.blend_constant.map(f32::to_bits);
        let constant = [0, 0, red, green, blue, alpha];
        let constant = Self::near(self.memory.put_words(&constant)?);
        self.words
            .command(code::BLEND_CONSTANT, &[constant | IS_THERE]);

        const COUNTS_PRIMITIVES: u32 = 1 << 25;
        let discards = u32::from(own.discards_all) << 30;
        self.words
            .command(code::STREAM_OUT, &[discards | COUNTS_PRIMITIVES, 0, 0, 0]);
        self.words
            .command(code::TOPOLOGY, &[shape_code(own.topology)]);
        if generation >= Generation::Gfx12Half {
            const IN_TURN: u32 = 0;
            const WHERE_FREE: u32 = 1 << 4;
            let how = match generation >= Generation::Xe2 || own.has_restart {
                true => IN_TURN,
                false => WHERE_FREE,
            };
            let first = how | u32::from(own.has_restart) << 3;
            const LISTS: u32 = 2 | 1 << 8 | 2 << 16;
            const STRIPS: u32 = 3 | 1 << 8 | 31 << 16;
            self.words
                .command(code::VERTEX_DISTRIBUTION, &[first, LISTS, STRIPS]);
        }
        self.are_indices_changed = true;
        self.are_extras_changed = true;
        Ok(())
    }

    fn write_raster(&mut self, native: &RenderNative, has_lines: bool) {
        const NEAR_CLIPS: u32 = 1;
        const FAR_CLIPS: u32 = 1 << 26;
        const HAS_SCISSORS: u32 = 1 << 1;
        const BIASES: u32 = 0b111 << 7;
        const BY_SAMPLES: u32 = 1 << 12;
        const BY_NEW_RULES: u32 = 2 << 22;
        const VALUES_IN_ORDER: u32 = 1 << 27;
        let own = self.bound.state;
        let raster = &native.state.raster;
        let culls = match own.cull {
            Cull::Both => 0,
            Cull::None => 1,
            Cull::Front => 2,
            Cull::Back => 3,
        };
        let fills = match own.fill {
            Fill::Solid => 0,
            Fill::Lines => 1,
            Fill::Points => 2,
        };
        let is_thin =
            has_lines && !raster.has_smooth_lines && native.state.multisampling.samples <= 1;
        let rules = if is_thin {
            0
        } else {
            BY_SAMPLES | BY_NEW_RULES
        };
        let clips = match raster.clips_depth {
            true => NEAR_CLIPS | FAR_CLIPS,
            false => 0,
        };
        let has_values = native
            .fragment_facts()
            .is_some_and(|facts| facts.has_vertex_values);
        let first = clips
            | HAS_SCISSORS
            | fills << 3
            | fills << 5
            | if own.bias.is_some() { BIASES } else { 0 }
            | rules
            | culls << 16
            | u32::from(!own.front_is_clockwise) << 21
            | u32::from(raster.is_conservative) << 24
            | if has_values { VALUES_IN_ORDER } else { 0 };
        let bias = own.bias.map_or([0; 3], |bias| {
            [bias.constant, bias.slope, bias.clamp].map(|part| part.0)
        });
        self.words
            .command(code::RASTER, &[first, bias[0], bias[1], bias[2]]);
    }

    fn write_depth_state(&mut self, own: &DepthStencil) {
        let rendering = self.bound.rendering.as_ref();
        let has_depth = rendering.is_some_and(|rendering| rendering.depth.is_some());
        let has_stencil = rendering.is_some_and(|rendering| rendering.stencil.is_some());
        let mut words = [0; 3];
        if let Some(compare) = own.depth_compare.filter(|_| has_depth) {
            words[0] |= u32::from(own.writes_depth) | 1 << 1 | compare_code(compare) << 5;
        }
        if let Some([front, back]) = own.stencil.filter(|_| has_stencil) {
            const TESTS: u32 = 1 << 3;
            const BOTH_SIDES: u32 = 1 << 4;
            let writes = u32::from(front.write_mask != 0 || back.write_mask != 0);
            words[0] |= TESTS
                | BOTH_SIDES
                | writes << 2
                | compare_code(front.compare) << 8
                | change_code(back.on_pass) << 11
                | change_code(back.on_depth_fail) << 14
                | change_code(back.on_fail) << 17
                | compare_code(back.compare) << 20
                | change_code(front.on_pass) << 23
                | change_code(front.on_depth_fail) << 26
                | change_code(front.on_fail) << 29;
            words[1] = u32::from_le_bytes([
                back.write_mask,
                back.read_mask,
                front.write_mask,
                front.read_mask,
            ]);
            words[2] = u32::from(back.reference) | u32::from(front.reference) << 8;
        }
        self.words.command(code::DEPTH_STENCIL, &words);
        if self.generation() >= Generation::Gfx12 {
            let bounds = own.depth_bounds.filter(|_| has_depth);
            let ends = bounds.map_or([0, 1.0f32.to_bits()], |ends| ends.map(|end| end.0));
            let body = [bounds.is_some().into(), ends[0], ends[1]];
            self.words.command(code::DEPTH_BOUNDS, &body);
        }
    }

    /// Older GPUs mix up vertices of addresses that differ only in their upper half.
    fn check_fetched(&mut self, address: u64) {
        let high = (address >> 32) as u32;
        let is_other = self.fetched_high.replace(high) != Some(high);
        if is_other && self.generation() < Generation::Gfx11 {
            self.words.flush(flush::VERTICES | flush::ENGINE_WAITS);
        }
    }

    fn write_vertex_buffers(&mut self, native: &RenderNative) {
        const CHANGES: u32 = 1 << 14;
        const NOTHING: u32 = 1 << 13;
        const BY_CACHE: u32 = 1 << 25;
        let has_strides = native.state.dynamic.has(Dynamic::STRIDES);
        let kind = self.driver.kinds.usual();
        let through = match self.generation() >= Generation::Gfx12 {
            true => BY_CACHE,
            false => 0,
        };
        let mut strides = [None; MOST_BUFFERS];
        for own in &native.state.attributes {
            if let Some(stride) = strides.get_mut(usize::from(own.buffer)) {
                *stride = Some(own.stride);
            }
        }
        let mut words = Vec::new();
        for (place, stride) in strides.iter().enumerate() {
            let Some(stride) = *stride else { continue };
            let (range, given) = self.bound.vertices.get(place).copied().unwrap_or_default();
            let stride = match has_strides {
                true => given.unwrap_or(stride),
                false => stride,
            };
            let is_there = range.address != 0 && range.bytes != 0;
            let nothing = if is_there { 0 } else { NOTHING };
            if is_there {
                self.check_fetched(range.address);
            }
            let [low, high] = halves(range.address);
            let first =
                stride & 0xFFF | nothing | CHANGES | kind << 16 | through | (place as u32) << 26;
            let bytes = range.bytes.min(u32::MAX.into()) as u32;
            words.extend([first, low, high, bytes]);
        }
        if !words.is_empty() {
            self.words.command(code::VERTEX_BUFFERS, &words);
        }
    }

    fn write_indices(&mut self) {
        const RESTARTS: u32 = 1 << 8;
        const PACKS: u32 = 1 << 9;
        const DISTRIBUTES: u32 = 1 << 12;
        const BY_CACHE: u32 = 1 << 11;
        let generation = self.generation();
        let mut flags = PACKS;
        if generation >= Generation::Gfx12Half {
            flags |= DISTRIBUTES;
        }
        if self.bound.state.has_restart {
            flags |= RESTARTS;
        }
        let indices = self.bound.indices;
        let kind = indices.map_or(IndexKind::ThirtyTwo, |own| own.kind);
        let (last, format) = match kind {
            IndexKind::Eight => (0xFF, 0),
            IndexKind::Sixteen => (0xFFFF, 1),
            IndexKind::ThirtyTwo => (u32::MAX, 2),
        };
        self.words.command_with(code::VERTEX_FETCH, flags, &[last]);
        if let Some(own) = indices {
            self.check_fetched(own.range.address);
            let through = match generation >= Generation::Gfx12 {
                true => BY_CACHE,
                false => 0,
            };
            let [low, high] = halves(own.range.address);
            let first = self.driver.kinds.usual() | format << 8 | through;
            let bytes = own.range.bytes.min(u32::MAX.into()) as u32;
            self.words
                .command(code::INDEX_BUFFER, &[first, low, high, bytes]);
        }
    }

    /// Hands a stage its words, which take effect with the names of its surfaces.
    fn write_constants(&mut self, constants: u32, bindings: [u32; 2], count: u32, from: u64) {
        let mut body = [0; 10];
        if count > 0 {
            body[1] = count << 16;
            [body[8], body[9]] = halves(from);
        }
        let kind = self.driver.kinds.usual() << 8;
        self.words.command_with(constants, kind, &body);
        let [bindings, table] = bindings;
        self.words.command(bindings, &[table]);
    }

    /// Gives both shaders their words; where those of the vertex shader are.
    fn give_words(&mut self, native: &RenderNative) -> Result<u64, GpuError> {
        let generation = self.generation();
        let words = self.user_words(&native.vertex, 0, [0; 3])?;
        let vertex_at = self.memory.put_words(&words)?;
        let count = native.vertex.word_registers(generation);
        let bindings = [code::VERTEX_BINDINGS, 0];
        self.write_constants(code::VERTEX_CONSTANTS, bindings, count, vertex_at);
        let (count, from) = match &native.fragment {
            Some((fragment, _)) => {
                let words = self.user_words(fragment, 0, [0; 3])?;
                let from = self.memory.put_words(&words)?;
                (fragment.word_registers(generation), from)
            }
            None => (0, 0),
        };
        let bindings = [code::FRAGMENT_BINDINGS, self.targets];
        self.write_constants(code::FRAGMENT_CONSTANTS, bindings, count, from);
        Ok(vertex_at)
    }

    /// Writes all that has changed since the last draw but for the shaders' words.
    fn prepare_draw(&mut self) -> Result<Option<Arc<RenderNative>>, GpuError> {
        let Some(native) = self.render.clone() else {
            return Ok(None);
        };
        self.select(Mode::Drawing);
        if core::mem::take(&mut self.is_pipeline_changed) {
            self.write_room(&native);
            self.words.list.extend_from_slice(&native.words);
            let scratch = self.scratch_place(ScratchStage::Vertices);
            let vertex = native.vertex_words(self.driver, scratch);
            self.words.command(code::VERTEX_SHADER, &vertex);
            let scratch = self.scratch_place(ScratchStage::Fragments);
            let fragment = native.fragment_words(self.driver, scratch);
            self.words.command(code::FRAGMENT_SHADER, &fragment);
            self.are_extras_changed = true;
        }
        if core::mem::take(&mut self.bound.is_state_changed) {
            self.write_state(&native)?;
        }
        if core::mem::take(&mut self.are_extras_changed) {
            let counts = self.counts_samples > 0;
            let extras = native.fragment_extras(self.generation(), counts);
            self.words.command(code::FRAGMENT_EXTRAS, &[extras]);
        }
        if core::mem::take(&mut self.bound.is_view_changed) {
            self.write_view(&native)?;
        }
        if core::mem::take(&mut self.bound.are_vertices_changed) {
            self.write_vertex_buffers(&native);
        }
        if core::mem::take(&mut self.are_indices_changed) {
            self.write_indices();
        }
        Ok(Some(native))
    }

    fn wants_numbers(native: &RenderNative) -> bool {
        native.vertex.compiled.user_data.iter().any(|data| {
            matches!(
                data,
                UserData::BaseVertex | UserData::BaseInstance | UserData::DrawIndex
            )
        })
    }

    pub(super) fn draw(&mut self, draw: Draw) -> Result<(), GpuError> {
        if let Draw::Meshes { .. } | Draw::IndirectMeshes { .. } = draw {
            return Err(GpuError::Invalid(
                "a draw of meshes that wasn't written out",
            ));
        }
        let Some(native) = self.prepare_draw()? else {
            return Ok(());
        };
        let (has_indices, body) = match draw {
            Draw::Vertices {
                vertices,
                instances,
                first_vertex,
                first_instance,
            } => (
                false,
                [vertices, first_vertex, instances, first_instance, 0],
            ),
            Draw::Indices {
                indices,
                instances,
                first_index,
                base_vertex,
                first_instance,
            } => (
                true,
                [
                    indices,
                    first_index,
                    instances,
                    first_instance,
                    base_vertex as u32,
                ],
            ),
            Draw::Indirect {
                arguments,
                stride,
                count,
                has_indices,
            } => return self.draw_from(&native, arguments, stride, count, has_indices),
            Draw::Meshes { .. } | Draw::IndirectMeshes { .. } => return Ok(()),
        };
        let [count, first, instances, first_instance, base] = body;
        if count == 0 || instances == 0 || has_indices && self.bound.indices.is_none() {
            return Ok(());
        }
        let numbers = DrawNumbers {
            base_vertex: if has_indices { base } else { first },
            base_instance: first_instance,
            draw_index: 0,
        };
        if Self::wants_numbers(&native) && self.numbers != numbers {
            self.numbers = numbers;
            self.bound.points[0].is_changed = true;
        }
        if core::mem::take(&mut self.bound.points[0].is_changed) {
            self.give_words(&native)?;
        }
        let by_predicate = self.predicate.is_some();
        self.write_draw(has_indices, by_predicate, Some(body));
        Ok(())
    }

    /// A draw of the numbers given, or of those in the engine's registers.
    fn write_draw(&mut self, has_indices: bool, by_predicate: bool, numbers: Option<[u32; 5]>) {
        const BY_INDEX: u32 = 1 << 8;
        const BY_PREDICATE: u32 = 1 << 8;
        const FROM_REGISTERS: u32 = 1 << 10;
        let mut flags = if by_predicate { BY_PREDICATE } else { 0 };
        if numbers.is_none() {
            flags |= FROM_REGISTERS;
        }
        let mut body = [0; 6];
        body[0] = if has_indices { BY_INDEX } else { 0 };
        body[1..].copy_from_slice(&numbers.unwrap_or_default());
        self.words.command_with(code::DRAW, flags, &body);
    }

    /// Puts how many draws there are where the predicate's first number is read from, or none
    /// where the program's predicate says so.
    fn prepare_count(&mut self, address: u64) -> Result<(), GpuError> {
        const COUNT: u32 = 0;
        let from = match self.predicate {
            Some(_) => {
                let own = self.memory.put_words(&[0; 2])?;
                self.words.store_word(own, 0);
                let number = register::NUMBERS + COUNT * 8;
                self.words.load_register(number, address);
                self.words.store_register_if(number, own);
                self.words.finish(0);
                own
            }
            None => address,
        };
        self.words.load_register(register::PREDICATE_FIRST, from);
        self.words.set_register(register::PREDICATE_FIRST + 4, 0);
        self.words.set_register(register::PREDICATE_SECOND + 4, 0);
        Ok(())
    }

    fn draw_from(
        &mut self,
        native: &RenderNative,
        arguments: u64,
        stride: u32,
        count: DrawCount,
        has_indices: bool,
    ) -> Result<(), GpuError> {
        if has_indices && self.bound.indices.is_none() {
            return Ok(());
        }
        let own_bytes = if has_indices { 20 } else { 16 };
        let stride = u64::from(if stride == 0 { own_bytes } else { stride });
        let (base_at, instance_at) = if has_indices { (12, 16) } else { (8, 12) };
        let most = match count {
            DrawCount::Known(count) => count,
            DrawCount::At { address, most } => {
                self.prepare_count(address)?;
                most
            }
        };
        let is_counted = matches!(count, DrawCount::At { .. });
        let wants_numbers = Self::wants_numbers(native);
        for draw in 0..most {
            let own = arguments + u64::from(draw) * stride;
            if is_counted {
                self.words.set_register(register::PREDICATE_SECOND, draw);
                self.words.predicate(match draw {
                    0 => Test::Different,
                    _ => Test::ChangesWhereEqual,
                });
            }
            if wants_numbers {
                self.numbers.draw_index = draw;
                let words_at = self.give_words(native)?;
                self.copy_numbers(native, words_at, own + base_at, own + instance_at);
            } else if core::mem::take(&mut self.bound.points[0].is_changed) {
                self.give_words(native)?;
            }
            for (register, at) in [
                (register::VERTICES, 0),
                (register::INSTANCES, 4),
                (register::FIRST_VERTEX, 8),
                (register::FIRST_INSTANCE, instance_at),
            ] {
                self.words.load_register(register, own + at);
            }
            match has_indices {
                true => self
                    .words
                    .load_register(register::BASE_VERTEX, own + base_at),
                false => self.words.set_register(register::BASE_VERTEX, 0),
            }
            let by_predicate = is_counted || self.predicate.is_some();
            self.write_draw(has_indices, by_predicate, None);
        }
        if wants_numbers {
            self.bound.points[0].is_changed = true;
        }
        if is_counted {
            self.write_predicate();
        }
        Ok(())
    }

    /// Copies a draw's numbers from its arguments to where the vertex shader's words are.
    fn copy_numbers(&mut self, native: &RenderNative, words_at: u64, base: u64, instance: u64) {
        let mut is_copied = false;
        for (place, data) in (0..).zip(&native.vertex.compiled.user_data) {
            let from = match data {
                UserData::BaseVertex => base,
                UserData::BaseInstance => instance,
                _ => continue,
            };
            self.words.copy_word(from, words_at + place * 4);
            is_copied = true;
        }
        if is_copied {
            self.words.finish(flush::FRAGMENTS_DONE);
            self.words.flush(flush::CONSTANTS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_have_the_places_that_apis_say() {
        let usual = sample_places(4, None);
        assert_eq!(usual[6], 0x62 | 0xE6 << 8 | 0x2A << 16 | 0xAE << 24);
        assert_eq!(usual[7], 0xCC | 0x44 << 8 | 0x88 << 16);
        let mut chosen = [[0; 2]; 16];
        chosen[1] = [3, 9];
        let own = sample_places(2, Some(&chosen));
        assert_eq!(own[7], 0x39 << 8 | 0x88 << 16);
        assert_eq!(own[6], usual[6]);
    }
}
