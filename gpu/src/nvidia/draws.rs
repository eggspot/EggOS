//! Draws, and the state around them.

use super::encoder::{Counts, DrawNumbers, Encoder};
use super::entries::{compare_code, part_offset};
use super::formats::{depth_code, page_kind, texel_format};
use super::layout::{block_of, is_in_rows, kind_of, level_rows};
use super::macros::{self, Draws, EVERY_INSTANCE, number};
use super::pipelines::{FRAGMENT_GROUP, MOST_ATTRIBUTES, RenderNative, VERTEX_GROUP};
use super::words::{Engine, Words, compute, draw, halves};
use super::{MOST_IMAGES, MOST_SAMPLERS, NvidiaDriver};
use crate::bound::{MOST_VIEWPORTS, overlap};
use crate::command::{Draw, DrawCount, IndexKind, Range, Rectangle, Rendering, Target, Viewport};
use crate::driver::GpuError;
use crate::image::Dimension;
use crate::pipeline::{Cull, Fill, MOST_COLOURS, StencilChange, StencilSide};
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_shader_compiler::geometry::Assembly;
use eggos_shader_compiler::nvidia::{Generation, UserData};

const DRAWING: Engine = Engine::Drawing;
const ONE: u32 = 0x3F80_0000;
/// Where scratch memory is among a shader's addresses.
const SCRATCH_WINDOW: u32 = 0xFF00_0000;
/// Where memory that workgroups share is among them.
const SHARED_WINDOW: u32 = 0xFE00_0000;
/// The size of a pass without an area.
const LARGEST_SIDE: u32 = 16384;

const fn shape_code(topology: Assembly) -> u32 {
    match topology {
        Assembly::Points | Assembly::Patches(_) => 0x1,
        Assembly::Lines => 0x2,
        Assembly::LineStrip | Assembly::LineLoop => 0x3,
        Assembly::Triangles | Assembly::Quads => 0x4,
        Assembly::TriangleStrip | Assembly::QuadStrip => 0x5,
        Assembly::LinesAdjacency => 0xA,
        Assembly::LineStripAdjacency => 0xB,
        Assembly::TrianglesAdjacency => 0xC,
        Assembly::TriangleStripAdjacency => 0xD,
        Assembly::TriangleFan => 0x1015,
    }
}

const fn change_code(change: StencilChange) -> u32 {
    match change {
        StencilChange::Keep => 1,
        StencilChange::Zero => 2,
        StencilChange::Replace => 3,
        StencilChange::IncreaseToMost => 4,
        StencilChange::DecreaseToZero => 5,
        StencilChange::Invert => 6,
        StencilChange::Increase => 7,
        StencilChange::Decrease => 8,
    }
}

const COMPARES: u32 = 0x200;

/// What sets the engine up for lists of ours: all that no command and no pipeline changes, and
/// what must not be left over from the list before.
pub(super) fn start_words(driver: &NvidiaDriver) -> Vec<u32> {
    let mut words = Words::default();
    macros::load_all(&mut words);
    const ROOM_OF_4_KB: u32 = 1;
    words.one(DRAWING, draw::MACRO_ROOM, ROOM_OF_4_KB);
    const EVERY_CALL: u32 = 8;
    const SMOOTH: u32 = 0x1D01;
    const THREE: u32 = 3 | 3 << 16;
    const TWO: u32 = 2 | 2 << 16;
    const KEEPS_NORMALLY: u32 = 1 << 4;
    const ONE_AT_THE_END: u32 = 0b1110;
    const COUNTS_FROM_THE_START: u32 = 1 << 12;
    const FROM_THE_TOP: u32 = 1 << 2;
    const NO_HIDDEN_REGION: u32 = 0x3F;
    const BOTH: u32 = 3;
    let generation = driver.generation;
    let ahead = u32::from(generation >= Generation::Ada);
    for (method, value) in [
        (draw::RASTERISES, 1),
        (draw::DEPTH_COMPRESSION, 0),
        (draw::STENCIL_COMPRESSION, 0),
        (draw::ALIASED_LINE_WIDTH, 1),
        (draw::ARRAYS_RESTART, 0),
        (draw::BLEND_ALPHA_ALONE, 1),
        (draw::SAME_WRITTEN, 0),
        (draw::ONE_ROP, 0),
        (draw::TWO_SIDES, 1),
        (draw::COVERAGE_BY_ALPHA, 1),
        (draw::SHADES, SMOOTH),
        (draw::MOST_CALLS, EVERY_CALL),
        (draw::HIDDEN_COUNTS, 0),
        (draw::CODE_AHEAD, ahead),
        (draw::HEADER_VERSION, THREE),
        (draw::DRAWER_VERSION, TWO),
        (draw::VERTEX_CACHE, KEEPS_NORMALLY),
        (draw::BLEND_BY_FORMAT, 1 << 4),
        (draw::MISSING_ATTRIBUTES, ONE_AT_THE_END),
        (draw::VERTEX_NUMBERS, COUNTS_FROM_THE_START),
        (draw::SAMPLE_MASK_OUTPUT, BOTH),
        (draw::BLEND_SHORTCUTS, 1),
        (draw::FLOAT_BLEND, 1),
        (draw::BLEND_BY_TARGET, 1),
        (draw::ALPHA_TEST, 0),
        (draw::TWO_LIGHTS, 0),
        (draw::CLAMPS_COLOURS, 1),
        (draw::SATURATES, 0),
        (draw::COUNTS_SAMPLES, 0),
        (draw::COUNTERS, 0),
        (draw::POINT_SIZE, ONE),
        (draw::POINT_SPRITES, 1),
        (draw::POINT_SPRITE_WAY, FROM_THE_TOP),
        (draw::SMOOTH_POINTS, 0),
        (draw::FILL_BY_TRIANGLE, 0),
        (draw::SMOOTH_AREAS, 0),
        (draw::PIXEL_CENTRE, 0),
        (draw::HAS_SAMPLES, 1),
        (draw::COVERAGE_FROM_BEFORE, 1),
        (draw::COVERAGE_AFTER_TESTS, 0),
        (draw::LAYER_BY_VIEWPORT, 0),
        (draw::WINDOW_ORIGIN, 0),
        (draw::WINDOW_CLIP, 0),
        (draw::CLIP_NUMBERS, 0),
        (draw::HIDDEN_TESTS, 0),
        (draw::HIDDEN_REGION, NO_HIDDEN_REGION),
        (draw::SCALES_VIEWPORTS, 1),
        (draw::MANY_TARGETS, 1),
        (draw::POINT_CENTRE, 0),
        (draw::EDGE_FLAG, 1),
        (draw::SAMPLERS_BY_IMAGE, 0),
        (draw::SHAPE_BY_STATE, 1),
        (draw::HAS_MESHES, 0),
        (draw::STREAM, 0),
        (draw::BIAS_BY_FORMAT, 1),
        (draw::SCRATCH_WINDOW, SCRATCH_WINDOW),
    ] {
        words.one(DRAWING, method, value);
    }
    if generation >= Generation::Ampere {
        const FROM_A_CONSTANT: u32 = 2;
        words.one(DRAWING, draw::RATE_TABLE, FROM_A_CONSTANT);
    }
    for method in draw::CACHE_WAYS {
        words.one(DRAWING, method, KEEPS_NORMALLY);
    }
    words.run(DRAWING, draw::WINDOW_OFFSET, &[0; 2]);
    words.run(DRAWING, draw::COLOUR_COMPRESSION, &[0; MOST_COLOURS]);
    const SHARES_OF_SUBTILES: [u32; 2] = [0x2016_4010, 0x20];
    words.run(DRAWING, draw::SUBTILES, &SHARES_OF_SUBTILES);
    let warps = 0x8 | (driver.warps * 2) << 16;
    const REGISTER_MARKS: u32 = 0x1000_0080;
    words.run(DRAWING, draw::WARP_MARKS, &[warps, REGISTER_MARKS]);
    const UNUSED_STAGES: [u32; 4] = [0, 2, 3, 4];
    for stage in UNUSED_STAGES {
        words.one(DRAWING, draw::SHADERS + stage * 64, stage << 4);
    }
    const GROUPS: u32 = 5;
    const PLACES: u32 = 16;
    for group in 0..GROUPS {
        for place in 0..PLACES {
            let at = draw::CONSTANT_GROUPS + group * 32;
            words.one(DRAWING, at, place << 4);
        }
    }
    let [low, high] = halves(driver.zeros());
    words.run(DRAWING, draw::NO_VERTICES, &[high, low]);
    for buffer in 0..MOST_ATTRIBUTES as u32 {
        words.one(DRAWING, draw::VERTICES + buffer * 16, 0);
    }
    for (engine, headers, samplers) in [
        (DRAWING, draw::HEADERS, draw::SAMPLERS),
        (Engine::Computing, compute::HEADERS, compute::SAMPLERS),
    ] {
        for (method, start, most) in [
            (headers, driver.images.window(), MOST_IMAGES),
            (samplers, driver.samplers.window(), MOST_SAMPLERS),
        ] {
            let [low, high] = halves(start);
            words.run(engine, method, &[high, low, most - 1]);
        }
    }
    for (method, start) in [
        (compute::SHARED_WINDOW, SHARED_WINDOW),
        (compute::SCRATCH_WINDOW, SCRATCH_WINDOW),
    ] {
        words.run(Engine::Computing, method, &[0, start]);
    }
    words.list
}

/// How many layers draws of a pass may go to.
fn layers_of(rendering: &Rendering) -> u32 {
    let views = u32::BITS - rendering.view_mask.leading_zeros();
    rendering.layers.max(views).max(1)
}

impl Encoder<'_> {
    /// Points the GPU at the targets of a pass.
    pub(super) fn write_targets(&mut self, rendering: &Rendering) -> Result<(), GpuError> {
        self.enter(DRAWING);
        let layers = layers_of(rendering);
        let nothing = [0, 0, 64, 0, 0, 0, layers, 0, 0];
        for place in 0..MOST_COLOURS {
            let target = rendering.colours.get(place).and_then(Option::as_ref);
            let values = match target {
                Some(target) => self.colour_words(target, layers)?,
                None => nothing,
            };
            let at = draw::COLOUR_TARGETS + place as u32 * 64;
            self.words.run(DRAWING, at, &values);
        }
        const IN_ORDER: u32 = 0o76_543_210 << 4;
        let count = rendering.colours.len().clamp(1, MOST_COLOURS) as u32;
        self.words
            .one(DRAWING, draw::TARGET_COUNT, IN_ORDER | count);
        self.write_depth(rendering, layers)?;
        let area = &rendering.area;
        let sides = |start: i32, size: u32| {
            let end = (i64::from(start) + i64::from(size)).clamp(0, LARGEST_SIDE.into());
            let start = start.max(0) as u32;
            start.min(LARGEST_SIDE) | (end as u32).saturating_sub(start) << 16
        };
        let sides = [sides(area.x, area.width), sides(area.y, area.height)];
        self.words.run(DRAWING, draw::AREA, &sides);
        Ok(())
    }

    fn colour_words(&self, target: &Target, layers: u32) -> Result<[u32; 9], GpuError> {
        const IN_ROWS: u32 = 1 << 12;
        let view = &target.view;
        let description = &view.image.description;
        let layout = &view.image.layout;
        let level = view.first_level;
        let place = &layout.levels[level as usize];
        let format = texel_format(view.format, false).and_then(|own| own.target);
        let format = format.ok_or(GpuError::Unsupported("a target's format"))?;
        let kind = kind_of(description.format, layout);
        let start = self.driver.kinds.seen(view.image.address, kind)?;
        let start = start + part_offset(view, level, view.first_layer);
        let [low, high] = halves(start);
        let rows = level_rows(description, level);
        if is_in_rows(layout) {
            return Ok([high, low, place.row_bytes, rows, format, IN_ROWS, 1, 0, 0]);
        }
        let block = block_of(description, layout, level);
        let step = match description.dimension {
            Dimension::Three => place.slice_bytes,
            _ => layout.layer_bytes,
        };
        Ok([
            high,
            low,
            place.row_bytes / view.format.bytes(),
            rows,
            format,
            block.down << 4 | block.deep << 8,
            layers.min(view.layers.max(1)),
            (step >> 2) as u32,
            0,
        ])
    }

    fn write_depth(&mut self, rendering: &Rendering, layers: u32) -> Result<(), GpuError> {
        let target = rendering.depth.as_ref().or(rendering.stencil.as_ref());
        self.words
            .one(DRAWING, draw::HAS_DEPTH_TARGET, target.is_some().into());
        let Some(target) = target else {
            return Ok(());
        };
        let view = &target.view;
        let description = &view.image.description;
        let layout = &view.image.layout;
        let level = view.first_level;
        let place = &layout.levels[level as usize];
        let format = depth_code(description.format);
        let format = format.ok_or(GpuError::Unsupported("a depth's format"))?;
        let kind = page_kind(description.format);
        let start = self.driver.kinds.seen(view.image.address, kind)?;
        let [low, high] = halves(start + place.offset);
        let block = block_of(description, layout, level);
        let values = [
            high,
            low,
            format,
            block.down << 4,
            (layout.layer_bytes >> 2) as u32,
        ];
        let words = &mut self.words;
        words.run(DRAWING, draw::DEPTH_TARGET, &values);
        let size = [
            place.row_bytes / description.format.bytes(),
            level_rows(description, level),
            view.first_layer + layers.min(view.layers.max(1)),
        ];
        words.run(DRAWING, draw::DEPTH_SIZE, &size);
        words.one(DRAWING, draw::DEPTH_LAYER, view.first_layer);
        Ok(())
    }

    fn write_view(&mut self, native: &RenderNative) {
        const NOT_TURNED: u32 = 2 << 4 | 4 << 8 | 6 << 12;
        const FARTHEST: f32 = 65535.0;
        let whole = Rectangle {
            x: 0,
            y: 0,
            width: LARGEST_SIDE,
            height: LARGEST_SIDE,
        };
        let area = self.bound.rendering.as_ref();
        let area = area.map_or(whole, |rendering| rendering.area);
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
        for place in 0..count {
            let own = self.bound.viewports.get(place).copied().unwrap_or(none);
            let scale = [own.width / 2.0, own.height / 2.0];
            let centre = [own.x + scale[0], own.y + scale[1]];
            let (deep, start) = match raster.has_negative_depth {
                true => ((own.far - own.near) / 2.0, (own.far + own.near) / 2.0),
                false => (own.far - own.near, own.near),
            };
            let numbers = [scale[0], scale[1], deep, centre[0], centre[1], start];
            let mut values = [NOT_TURNED; 7];
            for (value, own) in values.iter_mut().zip(numbers) {
                *value = own.to_bits();
            }
            let place = place as u32;
            let at = draw::VIEWPORTS + place * 32;
            self.words.run(DRAWING, at, &values);
            let sides = |axis: usize| {
                let size = scale[axis].abs();
                let [first, last] = [centre[axis] - size, centre[axis] + size]
                    .map(|side| side.clamp(0.0, FARTHEST) as u32);
                first | (last - first) << 16
            };
            let values = [
                sides(0),
                sides(1),
                own.near.min(own.far).to_bits(),
                own.near.max(own.far).to_bits(),
            ];
            let at = draw::VIEWPORT_SIDES + place * 16;
            self.words.run(DRAWING, at, &values);
            let scissor = self.bound.scissors.get(place as usize).copied();
            let [left, top, right, bottom] =
                overlap(area, scissor.unwrap_or(area)).unwrap_or([0; 4]);
            let values = [1, left | right << 16, top | bottom << 16];
            let at = draw::SCISSORS + place * 16;
            self.words.run(DRAWING, at, &values);
        }
        let range = u32::from(!raster.has_negative_depth);
        self.words.one(DRAWING, draw::DEPTH_RANGE, range);
    }

    /// The words for what commands may change, and pipelines.
    fn write_state(&mut self, native: &RenderNative) {
        let own = self.bound.state;
        let raster = &native.state.raster;
        let rendering = self.bound.rendering.as_ref();
        let has_depth = rendering.is_some_and(|rendering| rendering.depth.is_some());
        let has_stencil = rendering.is_some_and(|rendering| rendering.stencil.is_some());
        let has_float_depth = rendering
            .and_then(|rendering| rendering.depth.as_ref())
            .is_none_or(|target| {
                let format = target.view.image.description.format;
                format.layout().numbers == crate::format::Numbers::Float
            });
        let words = &mut self.words;
        words.one(DRAWING, draw::SHAPE, shape_code(own.topology));
        words.one(DRAWING, draw::RASTERISES, (!own.discards_all).into());
        words.one(DRAWING, draw::RESTARTS, own.has_restart.into());

        const FROM_ZERO_TO_ONE: u32 = 1;
        const TO_THE_VIEWPORT: u32 = 1 << 16;
        const ANYWHERE: u32 = 3 << 16;
        const CLAMPS_PIXELS: u32 = 1 << 3 | 1 << 4;
        const CLIPS_SIDES: u32 = 2 << 11 | 1 << 1;
        const CLIPS_DEPTH: u32 = 3 << 11 | 2 << 1;
        let range = match (raster.clamps_depth, has_float_depth) {
            (true, _) => TO_THE_VIEWPORT,
            (false, true) => ANYWHERE,
            (false, false) => FROM_ZERO_TO_ONE,
        };
        let clips = match raster.clips_depth {
            true => CLIPS_DEPTH,
            false => CLIPS_SIDES,
        };
        words.one(DRAWING, draw::DEPTH_CLIP, range | CLAMPS_PIXELS | clips);

        let fill = match own.fill {
            Fill::Points => 0x1B00,
            Fill::Lines => 0x1B01,
            Fill::Solid => 0x1B02,
        };
        words.run(DRAWING, draw::FILLS, &[fill; 2]);
        let culled = match own.cull {
            Cull::Front => 0x404,
            Cull::None | Cull::Back => 0x405,
            Cull::Both => 0x408,
        };
        let front = if own.front_is_clockwise { 0x900 } else { 0x901 };
        let culls = [u32::from(own.cull != Cull::None), front, culled];
        words.run(DRAWING, draw::CULLS, &culls);
        words.one(DRAWING, draw::PROVOKES_LAST, raster.provokes_last.into());
        let has_bias = u32::from(own.bias.is_some());
        words.run(DRAWING, draw::HAS_BIAS, &[has_bias; 3]);
        if let Some(bias) = own.bias {
            words.one(DRAWING, draw::BIAS, bias.constant.0);
            words.one(DRAWING, draw::BIAS_SLOPE, bias.slope.0);
            words.one(DRAWING, draw::BIAS_CLAMP, bias.clamp.0);
        }
        let width = own.line_width.to_bits();
        words.run(DRAWING, draw::LINE_WIDTHS, &[width; 2]);
        let is_smooth = raster.has_smooth_lines.into();
        words.one(DRAWING, draw::SMOOTH_LINES, is_smooth);
        words.one(DRAWING, draw::LINES_BY_SAMPLES, is_smooth);
        words.one(DRAWING, draw::STIPPLES, raster.stipple.is_some().into());
        if let Some((factor, pattern)) = raster.stipple {
            let factor = u32::from(factor.max(1)) - 1;
            let stipple = factor | u32::from(pattern) << 8;
            words.one(DRAWING, draw::STIPPLE, stipple);
        }
        let is_conservative = raster.is_conservative;
        if is_conservative {
            const EXACT_BEFORE_ROUNDING: u32 = 1 << 8 | 1 << 12 | 3 << 16;
            words.one(DRAWING, draw::CONSERVATIVE_CONTROL, EXACT_BEFORE_ROUNDING);
        }
        words.one(DRAWING, draw::IS_CONSERVATIVE, is_conservative.into());

        let depth = &own.depth_stencil;
        let compare = depth.depth_compare.filter(|_| has_depth);
        words.one(DRAWING, draw::DEPTH_TEST, compare.is_some().into());
        let writes = compare.is_some() && depth.writes_depth;
        words.one(DRAWING, draw::DEPTH_WRITES, writes.into());
        if let Some(compare) = compare {
            let compare = COMPARES | compare_code(compare);
            words.one(DRAWING, draw::DEPTH_COMPARE, compare);
        }
        let bounds = depth.depth_bounds.filter(|_| has_depth);
        words.one(DRAWING, draw::HAS_BOUNDS, bounds.is_some().into());
        if let Some([least, most]) = bounds {
            words.run(DRAWING, draw::DEPTH_BOUNDS, &[least.0, most.0]);
        }
        let stencil = depth.stencil.filter(|_| has_stencil);
        words.one(DRAWING, draw::STENCIL_TEST, stencil.is_some().into());
        if let Some([front, back]) = stencil {
            let changes = |side: &StencilSide| {
                [
                    change_code(side.on_fail),
                    change_code(side.on_depth_fail),
                    change_code(side.on_pass),
                    COMPARES | compare_code(side.compare),
                ]
            };
            words.run(DRAWING, draw::STENCIL, &changes(&front));
            words.run(DRAWING, draw::BACK_STENCIL, &changes(&back));
            let numbers = [front.reference, front.read_mask, front.write_mask];
            let numbers = numbers.map(u32::from);
            words.run(DRAWING, draw::FRONT_REFERENCE, &numbers);
            words.one(DRAWING, draw::BACK_REFERENCE, back.reference.into());
            words.one(DRAWING, draw::BACK_READ, back.read_mask.into());
            words.one(DRAWING, draw::BACK_WRITTEN, back.write_mask.into());
        }

        let written = own.written & native.written;
        let channels: [u32; MOST_COLOURS] = core::array::from_fn(|place| {
            let own = written >> (4 * place) & 0xF;
            (0..4).fold(0, |all, channel| {
                all | (own >> channel & 1) << (4 * channel)
            })
        });
        words.run(DRAWING, draw::WRITTEN, &channels);
        let constant = own.blend_constant.map(f32::to_bits);
        words.run(DRAWING, draw::BLEND_CONSTANT, &constant);
        let mask = own.sample_mask & 0xFFFF;
        words.run(DRAWING, draw::SAMPLE_MASKS, &[mask; 4]);
        const FROM_THE_SHADER: u32 = 1 << 16;
        let layer = match native.vertex_facts.has_layer {
            true => FROM_THE_SHADER,
            false => self.bound.view_index,
        };
        words.one(DRAWING, draw::LAYER, layer);
    }

    fn write_vertices(&mut self, native: &RenderNative) {
        const HAS_BUFFER: u32 = 1 << 12;
        const MOST_STRIDE: u32 = 0xFFF;
        for buffer in 0..MOST_ATTRIBUTES as u32 {
            let bit = 1 << buffer;
            if native.buffers & bit == 0 {
                if self.vertex_buffers & bit != 0 {
                    self.words.one(DRAWING, draw::VERTICES + buffer * 16, 0);
                }
                continue;
            }
            let bound = self.bound.vertices.get(buffer as usize).copied();
            let (range, stride) = bound.unwrap_or((Range::default(), None));
            let attributes = &native.state.attributes;
            let known = attributes
                .iter()
                .find(|own| u32::from(own.buffer) == buffer)
                .map_or(0, |own| own.stride);
            let stride = stride.unwrap_or(known).min(MOST_STRIDE);
            let [low, high] = halves(range.address);
            let bytes = match range.address {
                0 => 0,
                _ => range.bytes,
            };
            let values = [HAS_BUFFER | stride, high, low];
            let at = draw::VERTICES + buffer * 16;
            self.words.run(DRAWING, at, &values);
            let [low, high] = halves(bytes);
            let at = draw::VERTEX_BYTES + buffer * 8;
            self.words.run(DRAWING, at, &[high & 0xFF, low]);
        }
        self.vertex_buffers = native.buffers;
    }

    fn write_indices(&mut self) -> Result<(), GpuError> {
        let own = self.bound.indices;
        let own = own.ok_or(GpuError::Invalid("a draw without its indices"))?;
        let (size, restart) = match own.kind {
            IndexKind::Eight => (0, 0xFF),
            IndexKind::Sixteen => (1, 0xFFFF),
            IndexKind::ThirtyTwo => (2, u32::MAX),
        };
        let [low, high] = halves(own.range.address);
        let words = &mut self.words;
        words.run(DRAWING, draw::INDICES, &[high, low]);
        let [low, high] = halves(own.range.bytes);
        words.run(DRAWING, draw::INDEX_BYTES, &[high & 0xFF, low]);
        words.one(DRAWING, draw::INDEX_SIZE, size);
        const INDEX: u32 = draw::RESTARTS + 4;
        words.one(DRAWING, INDEX, restart);
        Ok(())
    }

    /// Gives the shaders their constants: first the fragments', so that what macros change after
    /// that is the vertices'.
    fn write_constants(&mut self, native: &RenderNative) -> Result<(), GpuError> {
        const HAS_BUFFER: u32 = 1;
        let groups = Counts::Known([0; 3]);
        let fragment = native.fragment.as_ref();
        let fragment = fragment.map(|(shader, _)| (FRAGMENT_GROUP, shader));
        for (group, shader) in fragment.into_iter().chain([(VERTEX_GROUP, &native.vertex)]) {
            let (address, bytes) = self.put_constants(shader, 0, groups)?;
            let [low, high] = halves(address);
            let values = [bytes, high, low];
            self.words.run(DRAWING, draw::CONSTANTS, &values);
            let at = draw::CONSTANT_GROUPS + group * 32;
            self.words.one(DRAWING, at, HAS_BUFFER);
        }
        Ok(())
    }

    /// Writes all that has changed since the last draw.
    fn prepare(&mut self, native: &RenderNative, numbers: DrawNumbers) -> Result<(), GpuError> {
        self.enter(DRAWING);
        if core::mem::take(&mut self.is_pipeline_changed) {
            self.words.list.extend_from_slice(&native.words);
            self.bound.points[0].is_changed = true;
        }
        if core::mem::take(&mut self.bound.is_state_changed) {
            self.write_state(native);
        }
        if core::mem::take(&mut self.bound.is_view_changed) {
            self.write_view(native);
        }
        if core::mem::take(&mut self.bound.are_vertices_changed) {
            self.write_vertices(native);
        }
        let asks_for_numbers = native.vertex.compiled.user_data.iter().any(|data| {
            matches!(
                data,
                UserData::BaseVertex | UserData::BaseInstance | UserData::DrawIndex
            )
        });
        let has_new_numbers = asks_for_numbers && numbers != self.numbers;
        self.numbers = numbers;
        if core::mem::take(&mut self.bound.points[0].is_changed) || has_new_numbers {
            self.write_constants(native)?;
        }
        Ok(())
    }

    pub(super) fn draw(&mut self, draw: Draw) -> Result<(), GpuError> {
        let Some(native) = self.render.as_ref().map(Arc::clone) else {
            return Ok(());
        };
        match draw {
            Draw::Vertices {
                vertices,
                instances,
                first_vertex,
                first_instance,
            } => {
                if vertices == 0 || instances == 0 {
                    return Ok(());
                }
                let numbers = DrawNumbers {
                    base_vertex: first_vertex,
                    base_instance: first_instance,
                    draw_index: 0,
                };
                self.prepare(&native, numbers)?;
                self.write_bases(0, first_instance);
                let words = &mut self.words;
                words.run(DRAWING, draw::DRAW_CONTROL, &[EVERY_INSTANCE, instances]);
                words.run(DRAWING, draw::DRAW_VERTICES, &[first_vertex, vertices]);
            }
            Draw::Indices {
                indices,
                instances,
                first_index,
                base_vertex,
                first_instance,
            } => {
                if indices == 0 || instances == 0 {
                    return Ok(());
                }
                let base_vertex = base_vertex as u32;
                let numbers = DrawNumbers {
                    base_vertex,
                    base_instance: first_instance,
                    draw_index: 0,
                };
                self.prepare(&native, numbers)?;
                self.prepare_indices()?;
                self.write_bases(base_vertex, first_instance);
                let values = [EVERY_INSTANCE, instances, first_index, indices];
                self.words.run(DRAWING, draw::DRAW_CONTROL, &values);
            }
            Draw::Indirect {
                arguments,
                stride,
                count,
                has_indices,
            } => {
                let (count_at, most) = match count {
                    DrawCount::Known(count) => (0, count),
                    DrawCount::At { address, most } => (address, most),
                };
                if most == 0 {
                    return Ok(());
                }
                self.prepare(&native, DrawNumbers::default())?;
                if has_indices {
                    self.prepare_indices()?;
                }
                let place = |data| native.vertex.place_of(data);
                let own = Draws {
                    arguments,
                    count_at,
                    most,
                    stride,
                    places: [
                        place(UserData::BaseVertex),
                        place(UserData::BaseInstance),
                        place(UserData::DrawIndex),
                    ],
                };
                let program = match has_indices {
                    true => number::DRAW_INDICES,
                    false => number::DRAW,
                };
                self.words.call(program, &own.values());
                self.bases = None;
                self.bound.points[0].is_changed = true;
            }
            Draw::Meshes { .. } | Draw::IndirectMeshes { .. } => {
                return Err(GpuError::Invalid("a draw that was written out before"));
            }
        }
        Ok(())
    }

    fn prepare_indices(&mut self) -> Result<(), GpuError> {
        match core::mem::take(&mut self.are_indices_changed) {
            true => self.write_indices(),
            false => Ok(()),
        }
    }

    fn write_bases(&mut self, vertex: u32, instance: u32) {
        let bases = (vertex, instance);
        if self.bases.replace(bases) == Some(bases) {
            return;
        }
        self.words.run(DRAWING, draw::BASES, &[vertex, instance]);
        self.words.one(DRAWING, draw::VERTEX_NUMBER_BASE, vertex);
    }
}
