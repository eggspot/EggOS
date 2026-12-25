//! What shaders reach on the software device: the program's own memory by its address, and the
//! images in their tables. The rest is their stage's.

use super::entries::{Known, View};
use super::texture::{self, read_bytes, write_bytes};
use crate::image::ViewShape;
use crate::system::Lock;
use alloc::vec::Vec;
use eggos_shader_compiler::evaluate::{
    Bound, Component, Host, InputAt, Memory, SampleRequest, TexelRequest,
};
use eggos_shader_compiler::ir::{ImageQuery, SystemValue};

pub(super) const ALL_TABLES: usize = 16;

/// The tables and push constants of a draw or a dispatch.
#[derive(Debug, Clone)]
pub(super) struct Bindings {
    pub tables: [u64; ALL_TABLES],
    pub push_constants: Vec<u8>,
}

impl Bindings {
    pub(super) const fn new() -> Self {
        Self {
            tables: [0; ALL_TABLES],
            push_constants: Vec::new(),
        }
    }
}

/// What only a stage knows.
pub(super) trait Stage {
    fn system(&mut self, lane: usize, value: SystemValue) -> u64;
    fn input(&mut self, _lane: usize, _from: Component, _at: InputAt) -> u64 {
        0
    }
    fn output(&mut self, _lane: usize, _from: Component) -> u64 {
        0
    }
    fn set_output(&mut self, _lane: usize, _to: Component, _bits: u64) {}
    fn demoted(&mut self, _lane: usize) {}
}

pub(super) struct ShaderHost<'a, 'b, S> {
    pub bindings: &'a Bindings,
    pub known: &'a mut Known<'b>,
    /// Held while an atomic operation reads and writes.
    pub atomics: &'a Lock<()>,
    pub stage: S,
}

impl<S> ShaderHost<'_, '_, S> {
    fn entry(&self, bound: Bound) -> u32 {
        let Bound::Table { table, offset } = bound else {
            return 0;
        };
        let start = self.bindings.tables[usize::from(table) % ALL_TABLES];
        if start == 0 {
            return 0;
        }
        let mut number = [0; 4];
        read_bytes(start + u64::from(offset), &mut number);
        u32::from_le_bytes(number)
    }
}

impl<S: Stage> Host for ShaderHost<'_, '_, S> {
    fn read(&mut self, memory: Memory, address: u64, bytes: &mut [u8]) {
        match memory {
            Memory::Global => read_bytes(address, bytes),
            Memory::Table(table) => match self.bindings.tables[usize::from(table) % ALL_TABLES] {
                0 => bytes.fill(0),
                start => read_bytes(start + address, bytes),
            },
            Memory::PushConstant => {
                for (place, byte) in (address as usize..).zip(bytes) {
                    *byte = self
                        .bindings
                        .push_constants
                        .get(place)
                        .copied()
                        .unwrap_or(0);
                }
            }
            _ => bytes.fill(0),
        }
    }

    fn write(&mut self, memory: Memory, address: u64, bytes: &[u8]) {
        if memory == Memory::Global {
            write_bytes(address, bytes);
        }
    }

    fn begin_atomic(&mut self) {
        self.atomics.hold();
    }

    fn end_atomic(&mut self) {
        // SAFETY: `begin_atomic` took it on this thread, and the evaluator calls both in turn.
        unsafe { self.atomics.let_go() };
    }

    fn input(&mut self, lane: usize, from: Component, at: InputAt) -> u64 {
        self.stage.input(lane, from, at)
    }

    fn output(&mut self, lane: usize, from: Component) -> u64 {
        self.stage.output(lane, from)
    }

    fn set_output(&mut self, lane: usize, to: Component, bits: u64) {
        self.stage.set_output(lane, to, bits);
    }

    fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
        self.stage.system(lane, value)
    }

    fn demoted(&mut self, lane: usize) {
        self.stage.demoted(lane);
    }

    fn sample(&mut self, request: &SampleRequest) -> [u32; 5] {
        let view = self.entry(request.image);
        match self.known.view(view).as_deref() {
            Some(View::Image(view)) => {
                let number = request.sampler.map_or(0, |sampler| self.entry(sampler));
                let sampler = self.known.sampler(number);
                let plain = crate::image::Sampler::default();
                texture::sample(view, sampler.as_deref().unwrap_or(&plain), request)
            }
            Some(View::Texels(view)) => {
                let place = request.texel[0];
                let [red, green, blue, alpha] =
                    texture::load_from_buffer(view.address, view.format, view.texels, place);
                [red, green, blue, alpha, 1]
            }
            None => [0; 5],
        }
    }

    fn read_texel(&mut self, request: &TexelRequest) -> [u32; 4] {
        let view = self.entry(request.image);
        match self.known.view(view).as_deref() {
            Some(View::Image(view)) => texture::load(view, request),
            Some(View::Texels(view)) => {
                let place = request.texel[0];
                texture::load_from_buffer(view.address, view.format, view.texels, place)
            }
            None => [0; 4],
        }
    }

    fn write_texel(&mut self, request: &TexelRequest, texel: [u32; 4]) {
        let view = self.entry(request.image);
        match self.known.view(view).as_deref() {
            Some(View::Image(view)) => texture::store(view, request, texel),
            Some(View::Texels(view)) => {
                let place = request.texel[0];
                texture::store_in_buffer(view.address, view.format, view.texels, place, texel);
            }
            None => {}
        }
    }

    fn image(&mut self, image: Bound, query: ImageQuery, level: u32) -> [u32; 4] {
        let view = self.entry(image);
        match self.known.view(view).as_deref() {
            Some(View::Image(view)) => match query {
                ImageQuery::Levels => [view.levels, 0, 0, 0],
                ImageQuery::Samples => [view.image.description.samples.max(1), 0, 0, 0],
                ImageQuery::Size => {
                    let own = &view.image.description;
                    let [width, height, depth] = own.level_size(view.first_level + level);
                    let layers = match view.shape {
                        ViewShape::Cube => view.layers / 6,
                        _ => view.layers,
                    };
                    match view.shape {
                        ViewShape::One => [width, layers, 0, 0],
                        ViewShape::Two | ViewShape::Cube => [width, height, layers, 0],
                        ViewShape::Three => [width, height, depth, 0],
                    }
                }
            },
            Some(View::Texels(view)) => [view.texels, 0, 0, 0],
            None => [0; 4],
        }
    }
}
