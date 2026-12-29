//! Clears at the start of a pass: one rectangle over the area for all targets that begin with a
//! colour, a depth or a stencil of the program's.

use crate::builtin::{push_constant, write};
use crate::command::{Draw, LoadTarget, Rendering, Target};
use crate::format::Format;
use crate::image::{Compare, Float};
use crate::pipeline::{
    ColourTarget, DepthStencil, Dynamic, MOST_COLOURS, Multisampling, Raster, RenderState,
    StencilChange, StencilSide,
};
use alloc::vec::Vec;
use eggos_shader_compiler::builder::Builder;
use eggos_shader_compiler::geometry::Assembly;
use eggos_shader_compiler::ir::{
    Alu, Interpolation, Shader, Slot, Stage, SystemValue, Varying, Width, slot,
};

/// What the pipelines for clears differ in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub(crate) struct ClearKey {
    colours: [Option<Format>; MOST_COLOURS],
    depth: Option<Format>,
    clears_depth: bool,
    clears_stencil: bool,
    samples: u32,
    has_layers: bool,
}

pub(crate) struct Clear {
    pub key: ClearKey,
    /// The depth, then four words for each colour.
    pub constants: Vec<u32>,
    pub stencil: u8,
}

fn cleared(target: Option<&Target>) -> Option<([u32; 4], &Target)> {
    let target = target?;
    match target.load {
        LoadTarget::Clear(words) => Some((words, target)),
        LoadTarget::Keep | LoadTarget::Forget => None,
    }
}

/// What has to be cleared at the start of a pass, if anything.
pub(crate) fn clear_of(rendering: &Rendering) -> Option<Clear> {
    let mut colours = [None; MOST_COLOURS];
    let mut constants = alloc::vec![0; 1 + 4 * MOST_COLOURS];
    let mut samples = 1;
    for (place, target) in rendering.colours.iter().enumerate().take(MOST_COLOURS) {
        if let Some((words, target)) = cleared(target.as_ref()) {
            colours[place] = Some(target.view.format);
            constants[1 + 4 * place..][..4].copy_from_slice(&words);
            samples = target.view.image.description.samples;
        }
    }
    let depth = cleared(rendering.depth.as_ref());
    let stencil = cleared(rendering.stencil.as_ref());
    if let Some((words, _)) = depth {
        constants[0] = words[0];
    }
    let either = depth.or(stencil).map(|(_, target)| target);
    if let Some(target) = either {
        samples = target.view.image.description.samples;
    }
    if colours == [None; MOST_COLOURS] && either.is_none() {
        return None;
    }
    let last = colours.iter().rposition(Option::is_some);
    constants.truncate(1 + 4 * last.map_or(0, |last| last + 1));
    Some(Clear {
        key: ClearKey {
            colours,
            depth: either.map(|target| target.view.image.description.format),
            clears_depth: depth.is_some(),
            clears_stencil: stencil.is_some(),
            samples: samples.max(1),
            has_layers: rendering.layers > 1,
        },
        constants,
        stencil: stencil.map_or(0, |(words, _)| words[1] as u8),
    })
}

/// The draw that clears: a strip of four vertices for each layer.
pub(crate) fn clear_draw(rendering: &Rendering) -> Draw {
    Draw::Vertices {
        vertices: 4,
        instances: rendering.layers.max(1),
        first_vertex: 0,
        first_instance: 0,
    }
}

impl ClearKey {
    /// A strip of four vertices in the corners of the view, an instance for each layer.
    pub(crate) fn vertex(&self) -> Shader {
        let mut shader = Shader::new(Stage::Vertex);
        shader.outputs.push(Varying::float(slot::POSITION, 0xF));
        if self.has_layers {
            shader.outputs.push(Varying {
                float: false,
                interpolation: Interpolation::Flat,
                ..Varying::float(slot::LAYER, 1)
            });
        }
        let mut builder = Builder::new(shader);
        let vertex = builder.system(SystemValue::VertexIndex);
        let one = builder.integer(1);
        let is_right = builder.alu(Alu::And, &[vertex, one]);
        let is_below = builder.alu(Alu::ShiftRight, &[vertex, one]);
        let [near, far] = [-1.0, 1.0].map(|side| builder.float(side, Width::W32));
        let [x, y] = [is_right, is_below].map(|side| {
            let side = builder.is_nonzero(side);
            builder.select(side, far, near)
        });
        let depth = push_constant(&mut builder, 0);
        write(&mut builder, slot::POSITION, &[x, y, depth, far]);
        if self.has_layers {
            let layer = builder.system(SystemValue::InstanceIndex);
            write(&mut builder, slot::LAYER, &[layer]);
        }
        builder.finish()
    }

    pub(crate) fn fragment(&self) -> Option<Shader> {
        if self.colours == [None; MOST_COLOURS] {
            return None;
        }
        let mut shader = Shader::new(Stage::Fragment);
        let places = || (0..).zip(&self.colours).filter(|(_, own)| own.is_some());
        for (place, _) in places() {
            let place: u32 = place;
            shader.outputs.push(Varying::float(place as Slot, 0xF));
        }
        let mut builder = Builder::new(shader);
        for (place, _) in places() {
            let words = [0, 1, 2, 3].map(|word| push_constant(&mut builder, 1 + 4 * place + word));
            write(&mut builder, place as Slot, &words);
        }
        Some(builder.finish())
    }

    pub(crate) fn state(&self) -> RenderState {
        let stencil = StencilSide {
            on_pass: StencilChange::Replace,
            on_fail: StencilChange::Replace,
            on_depth_fail: StencilChange::Replace,
            read_mask: 0xFF,
            write_mask: 0xFF,
            ..StencilSide::default()
        };
        let targets = self.colours.map(|format| {
            format.map(|format| ColourTarget {
                format,
                blend: None,
                written: 0xF,
            })
        });
        RenderState {
            attributes: Vec::new(),
            assembly: Assembly::TriangleStrip,
            has_restart: false,
            raster: Raster {
                clips_depth: false,
                ..Raster::default()
            },
            depth_stencil: DepthStencil {
                depth_compare: self.clears_depth.then_some(Compare::Always),
                writes_depth: self.clears_depth,
                depth_bounds: None,
                stencil: self.clears_stencil.then_some([stencil; 2]),
            },
            depth_format: self.depth,
            multisampling: Multisampling {
                samples: self.samples,
                ..Multisampling::default()
            },
            targets: targets.to_vec(),
            logic: None,
            blend_constant: [Float::default(); 4],
            views: 0,
            dynamic: Dynamic::default(),
        }
    }
}
