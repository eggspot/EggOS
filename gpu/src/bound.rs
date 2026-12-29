//! What commands have said and bound so far, the same for every driver that writes a GPU's own
//! commands: a draw or a dispatch reads it, and only what changed since the last has to be
//! written again.

use crate::clears::Clear;
use crate::command::{
    BindPoint, Command, DynamicState, IndexKind, Range, Rectangle, Rendering, Viewport,
};
use crate::driver::{GpuError, Native};
use crate::image::{Compare, Float};
use crate::pipeline::{
    Cull, DepthBias, DepthStencil, Dynamic, Fill, MOST_PUSH_CONSTANTS, RenderState, StencilChange,
    StencilSide, TABLES,
};
use alloc::sync::Arc;
use alloc::vec::Vec;
use eggos_shader_compiler::geometry::Assembly;

/// The tables of ours come after the program's.
pub(crate) const ALL_TABLES: usize = 16;
pub(crate) const MOST_VIEWPORTS: usize = 16;
const _: () = assert!(TABLES < ALL_TABLES);

/// The driver's own part of a pipeline.
pub(crate) fn native_of<T: 'static>(native: &Native) -> Result<&Arc<T>, GpuError> {
    native
        .downcast_ref::<Arc<T>>()
        .ok_or(GpuError::Invalid("a pipeline of another driver"))
}

/// What is bound for a kind of pipelines.
#[derive(Debug, Clone)]
pub(crate) struct Point {
    pub tables: [u64; ALL_TABLES],
    pub constants: [u8; MOST_PUSH_CONSTANTS],
    /// Where the constants are in memory, once a shader has wanted them there.
    pub constants_at: Option<u64>,
    pub is_changed: bool,
}

impl Point {
    const NEW: Self = Self {
        tables: [0; ALL_TABLES],
        constants: [0; MOST_PUSH_CONSTANTS],
        constants_at: None,
        is_changed: true,
    };

    /// The word of the push constants at `place`.
    pub(crate) fn constant(&self, place: u32) -> u32 {
        let start = place as usize * 4;
        let bytes = self.constants.get(start..start + 4);
        bytes.map_or(0, |four| {
            u32::from_le_bytes([four[0], four[1], four[2], four[3]])
        })
    }

    /// Puts words at the start of the push constants.
    pub(crate) fn set_constants(&mut self, words: &[u32]) {
        for (to, word) in self.constants.chunks_exact_mut(4).zip(words) {
            to.copy_from_slice(&word.to_le_bytes());
        }
        self.constants_at = None;
        self.is_changed = true;
    }
}

/// All of the drawing state that commands or pipelines say.
#[derive(Debug, Clone, Copy)]
pub(crate) struct State {
    pub line_width: f32,
    pub bias: Option<DepthBias>,
    pub blend_constant: [f32; 4],
    pub depth_stencil: DepthStencil,
    pub cull: Cull,
    pub front_is_clockwise: bool,
    pub topology: Assembly,
    pub discards_all: bool,
    pub has_restart: bool,
    pub fill: Fill,
    /// The channels of each target that may be written, four bits each.
    pub written: u32,
    pub sample_mask: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Indices {
    pub range: Range,
    pub kind: IndexKind,
}

#[derive(Debug)]
pub(crate) struct Bound {
    /// For drawing and for computing.
    pub points: [Point; 2],
    pub state: State,
    pub is_state_changed: bool,
    /// Where each buffer of vertices is, and its stride where a command said it.
    pub vertices: Vec<(Range, Option<u32>)>,
    pub are_vertices_changed: bool,
    pub indices: Option<Indices>,
    pub viewports: Vec<Viewport>,
    pub scissors: Vec<Rectangle>,
    pub is_view_changed: bool,
    pub rendering: Option<Rendering>,
    pub view_index: u32,
}

/// What a clear puts aside.
pub(crate) struct Aside {
    state: State,
    point: Point,
    viewports: Vec<Viewport>,
    scissors: Vec<Rectangle>,
}

impl Bound {
    pub(crate) const fn new() -> Self {
        Self {
            points: [Point::NEW; 2],
            state: State {
                line_width: 1.0,
                bias: None,
                blend_constant: [0.0; 4],
                depth_stencil: DepthStencil {
                    depth_compare: None,
                    writes_depth: false,
                    depth_bounds: None,
                    stencil: None,
                },
                cull: Cull::None,
                front_is_clockwise: false,
                topology: Assembly::Triangles,
                discards_all: false,
                has_restart: false,
                fill: Fill::Solid,
                written: u32::MAX,
                sample_mask: u32::MAX,
            },
            is_state_changed: true,
            vertices: Vec::new(),
            are_vertices_changed: true,
            indices: None,
            viewports: Vec::new(),
            scissors: Vec::new(),
            is_view_changed: true,
            rendering: None,
            view_index: 0,
        }
    }

    fn point(&mut self, point: BindPoint) -> &mut Point {
        &mut self.points[match point {
            BindPoint::Drawing => 0,
            BindPoint::Compute | BindPoint::Rays => 1,
        }]
    }

    /// Takes note of a command that only says or binds something.
    pub(crate) fn take(&mut self, command: &Command) -> Result<(), GpuError> {
        match command {
            Command::SetTable {
                point,
                table,
                address,
            } => {
                let point = self.point(*point);
                if let Some(own) = point.tables.get_mut(usize::from(*table)) {
                    point.is_changed |= *own != *address;
                    *own = *address;
                }
            }
            Command::SetHeaps { .. } => {}
            Command::PushConstants {
                point,
                offset,
                bytes,
            } => {
                let point = self.point(*point);
                let start = usize::from(*offset);
                if let Some(own) = point.constants.get_mut(start..start + bytes.len()) {
                    own.copy_from_slice(bytes);
                }
                point.constants_at = None;
                point.is_changed = true;
            }
            Command::SetVertexBuffer {
                slot,
                range,
                stride,
            } => {
                let slot = usize::from(*slot);
                if slot >= self.vertices.len() {
                    self.vertices.resize(slot + 1, (Range::default(), None));
                }
                self.vertices[slot] = (*range, *stride);
                self.are_vertices_changed = true;
            }
            Command::SetIndexBuffer { range, kind } => {
                self.indices = Some(Indices {
                    range: *range,
                    kind: *kind,
                });
            }
            Command::SetViewports { first, viewports } => {
                place_all(&mut self.viewports, *first, viewports);
                self.is_view_changed = true;
            }
            Command::SetScissors { first, scissors } => {
                place_all(&mut self.scissors, *first, scissors);
                self.is_view_changed = true;
            }
            Command::SetDynamic(state) => self.set_dynamic(*state),
            _ => return Err(GpuError::Invalid("a command that binds nothing")),
        }
        Ok(())
    }

    /// Takes what a pipeline says and commands don't. `written` has four bits for the channels of
    /// each target.
    pub(crate) fn take_pipeline(&mut self, state: &RenderState, written: u32) {
        let has = |part: Dynamic| state.dynamic.has(part);
        let current = &mut self.state;
        if !has(Dynamic::LINE_WIDTH) {
            current.line_width = state.raster.line_width.get();
        }
        if !has(Dynamic::DEPTH_BIAS) {
            current.bias = state.raster.bias;
        }
        if !has(Dynamic::BLEND_CONSTANT) {
            current.blend_constant = state.blend_constant.map(Float::get);
        }
        let given = state.depth_stencil;
        let kept = current.depth_stencil;
        let mut next = given;
        if has(Dynamic::DEPTH_TEST) {
            next.depth_compare = kept.depth_compare;
            next.writes_depth = kept.writes_depth;
        }
        if has(Dynamic::DEPTH_BOUNDS) {
            next.depth_bounds = kept.depth_bounds;
        }
        if has(Dynamic::STENCIL_TEST) {
            next.stencil = kept.stencil;
        }
        if let (Some(sides), Some(before)) = (&mut next.stencil, kept.stencil) {
            for (side, before) in sides.iter_mut().zip(before) {
                if has(Dynamic::STENCIL_READ_MASK) {
                    side.read_mask = before.read_mask;
                }
                if has(Dynamic::STENCIL_WRITE_MASK) {
                    side.write_mask = before.write_mask;
                }
                if has(Dynamic::STENCIL_REFERENCE) {
                    side.reference = before.reference;
                }
            }
        }
        if next.stencil.is_none() {
            next.stencil = kept.stencil.map(|sides| {
                sides.map(|side| StencilSide {
                    compare: Compare::Always,
                    on_fail: StencilChange::Keep,
                    on_depth_fail: StencilChange::Keep,
                    on_pass: StencilChange::Keep,
                    ..side
                })
            });
        }
        current.depth_stencil = next;
        if !has(Dynamic::CULL) {
            current.cull = state.raster.cull;
        }
        if !has(Dynamic::FRONT) {
            current.front_is_clockwise = state.raster.front_is_clockwise;
        }
        if !has(Dynamic::TOPOLOGY) {
            current.topology = state.assembly;
        }
        if !has(Dynamic::DISCARDS_ALL) {
            current.discards_all = state.raster.discards_all;
        }
        if !has(Dynamic::RESTART) {
            current.has_restart = state.has_restart;
        }
        if !has(Dynamic::FILL) {
            current.fill = state.raster.fill;
        }
        if !has(Dynamic::WRITTEN_CHANNELS) {
            current.written = written;
        }
        if !has(Dynamic::SAMPLE_MASK) {
            current.sample_mask = state.multisampling.mask;
        }
        self.is_state_changed = true;
        self.is_view_changed = true;
        self.are_vertices_changed = true;
        self.points[0].is_changed = true;
    }

    fn set_dynamic(&mut self, state: DynamicState) {
        let own = &mut self.state;
        let mut sides = own.depth_stencil.stencil.unwrap_or_default();
        let mut is_stencil = true;
        match state {
            DynamicState::StencilReadMask([front, back]) => {
                (sides[0].read_mask, sides[1].read_mask) = (front, back);
            }
            DynamicState::StencilWriteMask([front, back]) => {
                (sides[0].write_mask, sides[1].write_mask) = (front, back);
            }
            DynamicState::StencilReference([front, back]) => {
                (sides[0].reference, sides[1].reference) = (front, back);
            }
            _ => is_stencil = false,
        }
        if is_stencil {
            own.depth_stencil.stencil = Some(sides);
        }
        match state {
            DynamicState::LineWidth(width) => own.line_width = width,
            DynamicState::DepthBias(bias) => own.bias = bias,
            DynamicState::BlendConstant(constant) => own.blend_constant = constant,
            DynamicState::DepthBounds(bounds) => {
                own.depth_stencil.depth_bounds = bounds.map(|ends| ends.map(Float::of));
            }
            DynamicState::Cull(cull) => own.cull = cull,
            DynamicState::FrontIsClockwise(is_clockwise) => own.front_is_clockwise = is_clockwise,
            DynamicState::Topology(topology) => own.topology = topology,
            DynamicState::DepthStencil(all) => own.depth_stencil = all,
            DynamicState::DiscardsAll(discards) => own.discards_all = discards,
            DynamicState::HasRestart(has_restart) => own.has_restart = has_restart,
            DynamicState::Fill(fill) => own.fill = fill,
            DynamicState::WrittenChannels(written) => own.written = written,
            DynamicState::SampleMask(mask) => own.sample_mask = mask,
            DynamicState::StencilReadMask(_)
            | DynamicState::StencilWriteMask(_)
            | DynamicState::StencilReference(_) => {}
        }
        self.is_state_changed = true;
        self.is_view_changed = true;
    }

    /// Takes note of the targets of the draws that follow.
    pub(crate) fn begin(&mut self, rendering: &Rendering) {
        self.view_index = rendering.view_mask.trailing_zeros() % u32::BITS;
        self.rendering = Some(rendering.clone());
        self.is_state_changed = true;
        self.is_view_changed = true;
        self.points[0].is_changed = true;
    }

    /// Binds what a clear at the start of a pass needs; what was bound before.
    pub(crate) fn start_clear(
        &mut self,
        state: &RenderState,
        clear: &Clear,
        area: Rectangle,
    ) -> Aside {
        let before = Aside {
            state: self.state,
            point: self.points[0].clone(),
            viewports: core::mem::take(&mut self.viewports),
            scissors: core::mem::take(&mut self.scissors),
        };
        self.take_pipeline(state, u32::MAX);
        self.points[0].set_constants(&clear.constants);
        for side in self.state.depth_stencil.stencil.iter_mut().flatten() {
            side.reference = clear.stencil;
        }
        self.viewports = alloc::vec![Viewport {
            x: area.x as f32,
            y: area.y as f32,
            width: area.width as f32,
            height: area.height as f32,
            near: 0.0,
            far: 1.0,
        }];
        self.scissors = alloc::vec![area];
        before
    }

    pub(crate) fn end_clear(&mut self, before: Aside) {
        self.state = before.state;
        self.points[0] = before.point;
        self.points[0].is_changed = true;
        self.viewports = before.viewports;
        self.scissors = before.scissors;
        self.is_state_changed = true;
        self.is_view_changed = true;
        self.are_vertices_changed = true;
    }
}

fn place_all<T: Copy + Default>(all: &mut Vec<T>, first: u32, own: &[T]) {
    let end = first as usize + own.len();
    if all.len() < end {
        all.resize(end, T::default());
    }
    all[first as usize..end].copy_from_slice(own);
}

/// The corners of what two rectangles share: left, top, right and bottom.
pub(crate) fn overlap(a: Rectangle, b: Rectangle) -> Option<[u32; 4]> {
    const LARGEST: i64 = 16384;
    let end = |start: i32, size: u32| (i64::from(start) + i64::from(size)).clamp(0, LARGEST);
    let left = a.x.max(b.x).max(0) as u32;
    let top = a.y.max(b.y).max(0) as u32;
    let right = end(a.x, a.width).min(end(b.x, b.width)) as u32;
    let bottom = end(a.y, a.height).min(end(b.y, b.height)) as u32;
    (left < right && top < bottom).then_some([left, top, right, bottom])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_overlap_in_what_both_have() {
        let own = |x, y, width, height| Rectangle {
            x,
            y,
            width,
            height,
        };
        let shared = overlap(own(-10, 5, 30, 20), own(10, 0, 100, 10));
        assert_eq!(shared, Some([10, 5, 20, 10]));
        assert_eq!(overlap(own(0, 0, 10, 10), own(10, 0, 5, 5)), None);
    }

    #[test]
    fn constants_are_kept_by_the_word() {
        let mut bound = Bound::new();
        let bytes = 0x1234_5678u32.to_le_bytes().into();
        bound
            .take(&Command::PushConstants {
                point: BindPoint::Compute,
                offset: 8,
                bytes,
            })
            .unwrap();
        assert_eq!(bound.points[1].constant(2), 0x1234_5678);
        assert_eq!(bound.points[1].constant(64), 0);
        assert_eq!(bound.points[0].constant(2), 0);
        assert!(bound.take(&Command::EndRendering).is_err());
    }
}
