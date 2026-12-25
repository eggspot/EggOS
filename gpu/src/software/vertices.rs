//! Fetches vertices, runs the vertex shader, and cuts what it gives into triangles on the
//! screen.

use super::entries::{Entries, Known};
use super::host::{Bindings, ShaderHost, Stage};
use super::texture::read_bytes;
use crate::command::{IndexKind, Range, Viewport};
use crate::pipeline::{Fill, Raster, RenderState};
use crate::system::Lock;
use crate::texel::small_to_float;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use eggos_shader_compiler::attributes::{Attribute, AttributeKind, AttributeLayout};
use eggos_shader_compiler::evaluate::{Component, Group, InputAt, run};
use eggos_shader_compiler::geometry::Assembly;
use eggos_shader_compiler::ir::{Shader, Slot, SystemValue, slot};

/// How many vertices are shaded together.
const BATCH: usize = 64;
/// Fixed places on the screen: so many bits after the point.
pub(super) const PLACE_BITS: u32 = 8;
/// How far beyond the viewport triangles may reach before they are cut.
const GUARD: f32 = 16.0;

/// The words a shader's outputs take, by slot and component.
#[derive(Debug, Clone, Default)]
pub(super) struct Varyings {
    places: BTreeMap<(Slot, u8), usize>,
}

impl Varyings {
    pub(super) fn of(shader: &Shader) -> Self {
        let mut places = BTreeMap::new();
        for varying in &shader.outputs {
            for slot in varying.slot..varying.slot + varying.slots.max(1) {
                for component in 0..4u8 {
                    if varying.components >> component & 1 != 0 {
                        let next = places.len();
                        places.entry((slot, component)).or_insert(next);
                    }
                }
            }
        }
        Self { places }
    }

    pub(super) fn count(&self) -> usize {
        self.places.len()
    }

    pub(super) fn place(&self, slot: Slot, component: u8) -> Option<usize> {
        self.places.get(&(slot, component)).copied()
    }
}

/// The numbers of a draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Counts {
    pub vertices: u32,
    pub instances: u32,
    pub first: u32,
    pub base_vertex: i32,
    pub first_instance: u32,
    pub number: u32,
    pub view: u32,
}

/// Where vertices come from.
pub(super) struct Buffers<'a> {
    pub vertices: &'a [(Range, Option<u32>)],
    pub indices: Option<(Range, IndexKind)>,
}

struct VertexStage<'a> {
    attributes: &'a [Attribute],
    buffers: &'a Buffers<'a>,
    /// The number of each lane's vertex.
    numbers: &'a [u32],
    instance: u32,
    counts: &'a Counts,
    has_indices: bool,
    varyings: &'a Varyings,
    /// The outputs of all lanes, one after another.
    outputs: &'a mut [u32],
}

fn attribute_numbers(attribute: &Attribute, bytes: &[u8]) -> [u32; 4] {
    let format = &attribute.format;
    let one = match format.kind {
        AttributeKind::Whole { .. } => 1,
        _ => 1f32.to_bits(),
    };
    let mut numbers = [0, 0, 0, one];
    let word = |at: usize, size: usize| {
        let mut own = [0; 4];
        own[..size].copy_from_slice(&bytes[at..at + size]);
        u32::from_le_bytes(own)
    };
    let as_number = |bits: u32, width: u32| -> u32 {
        let signed = (bits << (32 - width)) as i32 >> (32 - width);
        let most = |bits: u32| ((1u64 << bits) - 1) as f32;
        match format.kind {
            AttributeKind::Float => match width {
                32 => bits,
                width => small_to_float(bits, width as u8).to_bits(),
            },
            AttributeKind::Normalised { is_signed: true } => {
                (signed as f32 / most(width - 1)).max(-1.0).to_bits()
            }
            AttributeKind::Normalised { is_signed: false } => (bits as f32 / most(width)).to_bits(),
            AttributeKind::Whole { is_signed: true } => signed as u32,
            AttributeKind::Whole { is_signed: false } => bits,
            AttributeKind::Scaled { is_signed: true } => (signed as f32).to_bits(),
            AttributeKind::Scaled { is_signed: false } => (bits as f32).to_bits(),
        }
    };
    match format.layout {
        AttributeLayout::Tens => {
            let whole = word(0, 4);
            for (number, (first, width)) in
                numbers
                    .iter_mut()
                    .zip([(0, 10), (10, 10), (20, 10), (30, 2)])
            {
                *number = as_number(whole >> first & ((1 << width) - 1), width);
            }
        }
        AttributeLayout::Elevens => {
            let whole = word(0, 4);
            for (number, (first, width)) in numbers.iter_mut().zip([(0, 11), (11, 11), (22, 10)]) {
                let bits = whole >> first & ((1 << width) - 1);
                *number = small_to_float(bits, width).to_bits();
            }
        }
        layout => {
            let size = layout.bytes() as usize;
            let count = usize::from(format.components.clamp(1, 4));
            for (place, number) in numbers[..count].iter_mut().enumerate() {
                *number = as_number(word(place * size, size), size as u32 * 8);
            }
        }
    }
    if format.is_reversed {
        numbers.swap(0, 2);
    }
    numbers
}

impl VertexStage<'_> {
    fn attribute(&self, lane: usize, slot: Slot) -> [u32; 4] {
        let missing = [0, 0, 0, 1f32.to_bits()];
        let Some(attribute) = self.attributes.iter().find(|own| own.slot == slot) else {
            return missing;
        };
        let known = self.buffers.vertices.get(usize::from(attribute.buffer));
        let Some(&(range, stride)) = known else {
            return missing;
        };
        let number = match attribute.instances {
            None => self.numbers[lane],
            Some(0) => self.counts.first_instance,
            Some(each) => {
                let own = self.instance - self.counts.first_instance;
                self.counts.first_instance + own / each
            }
        };
        let size = match attribute.format.layout {
            AttributeLayout::Tens | AttributeLayout::Elevens => 4,
            layout => layout.bytes() * u32::from(attribute.format.components.clamp(1, 4)),
        };
        let stride = u64::from(stride.unwrap_or(attribute.stride));
        let start = u64::from(number) * stride + u64::from(attribute.offset);
        if range.address == 0 || start + u64::from(size) > range.bytes {
            return missing;
        }
        let mut bytes = [0; 16];
        read_bytes(range.address + start, &mut bytes[..size as usize]);
        attribute_numbers(attribute, &bytes)
    }
}

impl Stage for VertexStage<'_> {
    fn system(&mut self, lane: usize, value: SystemValue) -> u64 {
        u64::from(match value {
            SystemValue::VertexIndex => self.numbers[lane],
            SystemValue::InstanceIndex => self.instance,
            SystemValue::BaseVertex if self.has_indices => self.counts.base_vertex as u32,
            SystemValue::BaseVertex => self.counts.first,
            SystemValue::BaseInstance => self.counts.first_instance,
            SystemValue::DrawIndex => self.counts.number,
            SystemValue::ViewIndex => self.counts.view,
            _ => 0,
        })
    }

    fn input(&mut self, lane: usize, from: Component, _at: InputAt) -> u64 {
        let own = self.attribute(lane, from.slot);
        u64::from(own[usize::from(from.component % 4)])
    }

    fn output(&mut self, lane: usize, from: Component) -> u64 {
        let place = self.varyings.place(from.slot, from.component);
        place.map_or(0, |place| {
            u64::from(self.outputs[lane * self.varyings.count() + place])
        })
    }

    fn set_output(&mut self, lane: usize, to: Component, bits: u64) {
        if let Some(place) = self.varyings.place(to.slot, to.component) {
            self.outputs[lane * self.varyings.count() + place] = bits as u32;
        }
    }
}

/// What the vertices of an instance gave: for each place in the draw the number of its vertex,
/// or none where a strip ends, and the outputs of each vertex.
pub(super) struct Shaded {
    pub places: Vec<Option<u32>>,
    pub outputs: Vec<u32>,
}

/// What a draw needs beside its numbers.
pub(super) struct Shading<'a> {
    pub shader: &'a Shader,
    pub varyings: &'a Varyings,
    pub state: &'a RenderState,
    pub buffers: Buffers<'a>,
    pub bindings: &'a Bindings,
    pub entries: &'a Entries,
    pub atomics: &'a Lock<()>,
}

impl Shading<'_> {
    /// The number of the vertex at each place, `None` where a strip starts again.
    fn vertex_numbers(&self, counts: &Counts, has_indices: bool) -> Vec<Option<u32>> {
        let indices = self.buffers.indices.filter(|_| has_indices);
        let Some((range, kind)) = indices else {
            let first = counts.first;
            return (0..counts.vertices)
                .map(|place| Some(first.wrapping_add(place)))
                .collect();
        };
        let size = kind.bytes() as usize;
        let restart = u32::MAX >> (32 - size as u32 * 8);
        (0..counts.vertices)
            .map(|place| {
                let place = u64::from(counts.first) + u64::from(place);
                let start = place * size as u64;
                let mut bytes = [0; 4];
                if start + size as u64 <= range.bytes {
                    read_bytes(range.address + start, &mut bytes[..size]);
                }
                let index = u32::from_le_bytes(bytes);
                let is_restart = self.state.has_restart && index == restart;
                (!is_restart).then(|| index.wrapping_add(counts.base_vertex as u32))
            })
            .collect()
    }

    /// Runs the shader for all vertices of instance `instance`, each only once.
    pub(super) fn shade(&self, counts: &Counts, has_indices: bool, instance: u32) -> Shaded {
        let numbers = self.vertex_numbers(counts, has_indices);
        let mut known: BTreeMap<u32, u32> = BTreeMap::new();
        let mut unique = Vec::new();
        let places = numbers
            .iter()
            .map(|number| {
                number.map(|number| {
                    *known.entry(number).or_insert_with(|| {
                        unique.push(number);
                        unique.len() as u32 - 1
                    })
                })
            })
            .collect();
        let each = self.varyings.count();
        let mut outputs = alloc::vec![0; unique.len() * each.max(1)];
        let mut entries = Known::new(self.entries);
        for (numbers, outputs) in unique
            .chunks(BATCH)
            .zip(outputs.chunks_mut(BATCH * each.max(1)))
        {
            let mut host = ShaderHost {
                bindings: self.bindings,
                known: &mut entries,
                atomics: self.atomics,
                stage: VertexStage {
                    attributes: &self.state.attributes,
                    buffers: &self.buffers,
                    numbers,
                    instance: counts.first_instance.wrapping_add(instance),
                    counts,
                    has_indices,
                    varyings: self.varyings,
                    outputs,
                },
            };
            let _ = run(self.shader, Group::of(numbers.len()), &[], &mut host);
        }
        Shaded { places, outputs }
    }
}

/// The vertices of each primitive, first to last, by their places among those shaded.
pub(super) fn assemble(
    assembly: Assembly,
    places: &[Option<u32>],
    provokes_last: bool,
    mut each: impl FnMut(&[u32]),
) {
    for strip in places.split(Option::is_none) {
        let own: Vec<u32> = strip.iter().filter_map(|place| *place).collect();
        match assembly {
            Assembly::Points => own.chunks_exact(1).for_each(&mut each),
            Assembly::Lines => own.chunks_exact(2).for_each(&mut each),
            Assembly::LineStrip => own.windows(2).for_each(&mut each),
            Assembly::Triangles => own.chunks_exact(3).for_each(&mut each),
            Assembly::TriangleFan => {
                for pair in own.get(1..).unwrap_or(&[]).windows(2) {
                    match provokes_last {
                        true => each(&[own[0], pair[0], pair[1]]),
                        false => each(&[pair[0], pair[1], own[0]]),
                    }
                }
            }
            _ => {
                for (number, corners) in own.windows(3).enumerate() {
                    let [a, b, c] = [corners[0], corners[1], corners[2]];
                    match (number % 2 == 1, provokes_last) {
                        (false, _) => each(&[a, b, c]),
                        (true, true) => each(&[b, a, c]),
                        (true, false) => each(&[a, c, b]),
                    }
                }
            }
        }
    }
}

/// A corner after cutting: where it is, and how much of each of the primitive's vertices is in
/// it.
#[derive(Debug, Clone, Copy)]
struct Corner {
    place: [f32; 4],
    weights: [f32; 3],
}

/// A triangle on the screen, or a part of a line or a point.
#[derive(Debug, Clone)]
pub(super) struct Flat {
    /// Places in parts of a pixel.
    pub places: [[i64; 2]; 3],
    pub depths: [f32; 3],
    pub inverse_w: [f32; 3],
    pub weights: [[f32; 3]; 3],
    /// Where the outputs of the primitive's vertices start.
    pub vertices: [usize; 3],
    /// The one that gives the flat values.
    pub provoking: usize,
    pub is_front: bool,
    pub layer: u32,
    pub viewport: usize,
    pub number: u32,
    /// For points the place of its corner and its size.
    pub point: Option<([f32; 2], f32)>,
    /// Twice the area, always more than zero.
    pub area: i64,
}

/// What cutting and setting up triangles needs.
pub(super) struct Setup<'a> {
    pub varyings: &'a Varyings,
    pub outputs: &'a [u32],
    pub raster: &'a Raster,
    pub viewports: &'a [Viewport],
    /// The bits of the target's depth from zero to one, or none where it is a float.
    pub depth_bits: Option<u32>,
}

impl Setup<'_> {
    fn output(&self, vertex: usize, slot: Slot, component: u8) -> Option<u32> {
        let place = self.varyings.place(slot, component)?;
        self.outputs.get(vertex + place).copied()
    }

    fn float(&self, vertex: usize, slot: Slot, component: u8, missing: f32) -> f32 {
        self.output(vertex, slot, component)
            .map_or(missing, f32::from_bits)
    }

    fn position(&self, vertex: usize) -> [f32; 4] {
        [0, 1, 2, 3].map(|component| self.float(vertex, slot::POSITION, component, 0.0))
    }

    /// How far each corner is inside each plane that cuts.
    fn planes(&self, vertices: &[usize]) -> Vec<Plane> {
        let mut planes: Vec<Plane> = alloc::vec![
            Plane::Own([0.0, 0.0, 0.0, 1.0], f32::MIN_POSITIVE),
            Plane::Own([1.0, 0.0, 0.0, GUARD], 0.0),
            Plane::Own([-1.0, 0.0, 0.0, GUARD], 0.0),
            Plane::Own([0.0, 1.0, 0.0, GUARD], 0.0),
            Plane::Own([0.0, -1.0, 0.0, GUARD], 0.0),
        ];
        if self.raster.clips_depth {
            let near = match self.raster.has_negative_depth {
                true => [0.0, 0.0, 1.0, 1.0],
                false => [0.0, 0.0, 1.0, 0.0],
            };
            planes.push(Plane::Own(near, 0.0));
            planes.push(Plane::Own([0.0, 0.0, -1.0, 1.0], 0.0));
        }
        for distance in 0..8u8 {
            let slot = slot::CLIP_DISTANCE + Slot::from(distance / 4);
            if self.varyings.place(slot, distance % 4).is_some() {
                let mut own = [0.0; 3];
                for (own, &vertex) in own.iter_mut().zip(vertices) {
                    *own = self.float(vertex, slot, distance % 4, 0.0);
                }
                planes.push(Plane::Given(own));
            }
        }
        planes
    }

    /// Cuts a primitive of `vertices`, and hands what is left to `each` as triangles.
    pub(super) fn primitive(
        &self,
        vertices: &[usize],
        number: u32,
        layer: u32,
        each: &mut impl FnMut(Flat),
    ) {
        let first = vertices[0];
        let provoking = match self.raster.provokes_last {
            true => vertices[vertices.len() - 1],
            false => first,
        };
        let layer = layer + self.output(provoking, slot::LAYER, 0).unwrap_or(0);
        let viewport = self.output(provoking, slot::VIEWPORT, 0).unwrap_or(0) as usize;
        let mut corners: Vec<Corner> = vertices
            .iter()
            .enumerate()
            .map(|(place, &vertex)| {
                let mut weights = [0.0; 3];
                weights[place] = 1.0;
                Corner {
                    place: self.position(vertex),
                    weights,
                }
            })
            .collect();
        if corners
            .iter()
            .any(|own| own.place.iter().any(|one| one.is_nan()))
        {
            return;
        }
        for plane in self.planes(vertices) {
            corners = plane.cut(&corners);
            if corners.is_empty() {
                return;
            }
        }
        let own = |place: usize| vertices.get(place).copied().unwrap_or(first);
        let base = Base {
            vertices: [own(0), own(1), own(2)],
            provoking,
            layer,
            viewport,
            number,
        };
        match vertices.len() {
            1 => self.point(&base, &corners[0], each),
            2 => self.line(&base, &corners, each),
            _ => self.polygon(&base, &corners, each),
        }
    }

    fn on_screen(&self, base: &Base, corner: &Corner) -> OnScreen {
        let viewport = self
            .viewports
            .get(base.viewport)
            .or(self.viewports.first())
            .copied()
            .unwrap_or_default();
        let inverse = 1.0 / corner.place[3];
        let [x, y, z] = [0, 1, 2].map(|axis: usize| corner.place[axis] * inverse);
        let z = match self.raster.has_negative_depth {
            true => (z + 1.0) / 2.0,
            false => z,
        };
        let depth = viewport.near + z * (viewport.far - viewport.near);
        let depth = match self.raster.clamps_depth {
            true => {
                let [low, high] = [viewport.near, viewport.far];
                depth.clamp(low.min(high), low.max(high))
            }
            false => depth,
        };
        OnScreen {
            place: [
                viewport.x + (x + 1.0) / 2.0 * viewport.width,
                viewport.y + (y + 1.0) / 2.0 * viewport.height,
            ],
            depth,
            inverse_w: inverse,
            weights: corner.weights,
        }
    }

    fn polygon(&self, base: &Base, corners: &[Corner], each: &mut impl FnMut(Flat)) {
        use crate::pipeline::Cull;
        let own: Vec<OnScreen> = corners
            .iter()
            .map(|corner| self.on_screen(base, corner))
            .collect();
        let area: f64 = (0..own.len())
            .map(|place| {
                let [a, b] = [own[place].place, own[(place + 1) % own.len()].place];
                f64::from(a[0]) * f64::from(b[1]) - f64::from(b[0]) * f64::from(a[1])
            })
            .sum();
        let is_clockwise = area > 0.0;
        let is_front = is_clockwise == self.raster.front_is_clockwise;
        let is_culled = match self.raster.cull {
            Cull::None => false,
            Cull::Front => is_front,
            Cull::Back => !is_front,
            Cull::Both => true,
        };
        if is_culled || area == 0.0 {
            return;
        }
        let bias = self.depth_bias(&own);
        let own: Vec<OnScreen> = own
            .into_iter()
            .map(|corner| OnScreen {
                depth: corner.depth + bias,
                ..corner
            })
            .collect();
        match self.raster.fill {
            Fill::Solid => {
                for pair in own[1..].windows(2) {
                    self.flat(base, [own[0], pair[0], pair[1]], is_front, None, each);
                }
            }
            Fill::Lines => {
                for place in 0..own.len() {
                    let ends = [own[place], own[(place + 1) % own.len()]];
                    self.thick_line(base, ends, is_front, each);
                }
            }
            Fill::Points => {
                for &corner in &own {
                    self.square(base, corner, is_front, 1.0, each);
                }
            }
        }
    }

    fn depth_bias(&self, own: &[OnScreen]) -> f32 {
        let Some(bias) = self.raster.bias else {
            return 0.0;
        };
        let [a, b, c] = [own[0], own[1], own[own.len() - 1]];
        let edge = |to: OnScreen| {
            [
                to.place[0] - a.place[0],
                to.place[1] - a.place[1],
                to.depth - a.depth,
            ]
        };
        let [first, second] = [edge(b), edge(c)];
        let whole = first[0] * second[1] - first[1] * second[0];
        let slope = match whole != 0.0 {
            true => {
                let across = (first[2] * second[1] - second[2] * first[1]) / whole;
                let down = (second[2] * first[0] - first[2] * second[0]) / whole;
                across.abs().max(down.abs())
            }
            false => 0.0,
        };
        let step = match self.depth_bits {
            Some(bits) => 1.0 / (1u64 << bits) as f32,
            None => {
                let most = own.iter().map(|one| one.depth.abs()).fold(0.0f32, f32::max);
                let exponent = most.to_bits() >> 23;
                f32::from_bits(exponent.saturating_sub(23) << 23)
            }
        };
        let own = bias.constant.get() * step + bias.slope.get() * slope;
        match bias.clamp.get() {
            most if most > 0.0 => own.min(most),
            least if least < 0.0 => own.max(least),
            _ => own,
        }
    }

    fn line(&self, base: &Base, corners: &[Corner], each: &mut impl FnMut(Flat)) {
        if let [a, b] = corners {
            let ends = [a, b].map(|corner| self.on_screen(base, corner));
            self.thick_line(base, ends, true, each);
        }
    }

    /// A line as two triangles: as wide along the shorter axis, or across itself where lines
    /// are smooth.
    fn thick_line(
        &self,
        base: &Base,
        [a, b]: [OnScreen; 2],
        is_front: bool,
        each: &mut impl FnMut(Flat),
    ) {
        let half = self.raster.line_width.get().max(1.0) / 2.0;
        let [across, down] = [b.place[0] - a.place[0], b.place[1] - a.place[1]];
        let length = eggos_math::hypot(f64::from(across), f64::from(down)) as f32;
        if length == 0.0 {
            return;
        }
        let by = if self.raster.has_smooth_lines {
            [-down / length * half, across / length * half]
        } else if across.abs() >= down.abs() {
            [0.0, half]
        } else {
            [half, 0.0]
        };
        let moved = |own: OnScreen, sign: f32| OnScreen {
            place: [own.place[0] + by[0] * sign, own.place[1] + by[1] * sign],
            ..own
        };
        let [a, b, c, d] = [moved(a, 1.0), moved(b, 1.0), moved(b, -1.0), moved(a, -1.0)];
        self.flat(base, [a, b, c], is_front, None, each);
        self.flat(base, [a, c, d], is_front, None, each);
    }

    fn point(&self, base: &Base, corner: &Corner, each: &mut impl FnMut(Flat)) {
        let size = self.float(base.vertices[0], slot::POINT_SIZE, 0, 1.0);
        let own = self.on_screen(base, corner);
        self.square(base, own, true, size, each);
    }

    fn square(
        &self,
        base: &Base,
        middle: OnScreen,
        is_front: bool,
        size: f32,
        each: &mut impl FnMut(Flat),
    ) {
        if !(size > 0.0) {
            return;
        }
        let half = size / 2.0;
        let at = |x: f32, y: f32| OnScreen {
            place: [middle.place[0] + x * half, middle.place[1] + y * half],
            ..middle
        };
        let corner = at(-1.0, -1.0);
        let point = Some((corner.place, size));
        let [b, c, d] = [at(1.0, -1.0), at(1.0, 1.0), at(-1.0, 1.0)];
        self.flat(base, [corner, b, c], is_front, point, each);
        self.flat(base, [corner, c, d], is_front, point, each);
    }

    fn flat(
        &self,
        base: &Base,
        mut own: [OnScreen; 3],
        is_front: bool,
        point: Option<([f32; 2], f32)>,
        each: &mut impl FnMut(Flat),
    ) {
        let scale = (1u32 << PLACE_BITS) as f32;
        let fixed = |own: &OnScreen| {
            own.place
                .map(|along| eggos_math::rint(f64::from(along * scale)) as i64)
        };
        let area = |own: &[OnScreen; 3]| {
            let [a, b, c] = [fixed(&own[0]), fixed(&own[1]), fixed(&own[2])];
            (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])
        };
        if area(&own) < 0 {
            own.swap(1, 2);
        }
        let whole = area(&own);
        if whole == 0 {
            return;
        }
        each(Flat {
            places: [fixed(&own[0]), fixed(&own[1]), fixed(&own[2])],
            depths: own.map(|corner| corner.depth),
            inverse_w: own.map(|corner| corner.inverse_w),
            weights: own.map(|corner| corner.weights),
            vertices: base.vertices,
            provoking: base.provoking,
            is_front,
            layer: base.layer,
            viewport: base.viewport,
            number: base.number,
            point,
            area: whole,
        });
    }
}

/// What the triangles of a primitive have in common.
struct Base {
    vertices: [usize; 3],
    provoking: usize,
    layer: u32,
    viewport: usize,
    number: u32,
}

#[derive(Clone, Copy)]
struct OnScreen {
    place: [f32; 2],
    depth: f32,
    inverse_w: f32,
    weights: [f32; 3],
}

/// A plane that cuts: by the place of a corner, or by a distance for each vertex.
enum Plane {
    Own([f32; 4], f32),
    Given([f32; 3]),
}

impl Plane {
    fn distance(&self, corner: &Corner) -> f32 {
        match self {
            Plane::Own(plane, least) => {
                let sum: f32 = plane.iter().zip(corner.place).map(|(a, b)| a * b).sum();
                sum - least
            }
            Plane::Given(distances) => distances
                .iter()
                .zip(corner.weights)
                .map(|(a, b)| a * b)
                .sum(),
        }
    }

    /// What of a polygon, a line or a point is on the plane's good side.
    fn cut(&self, corners: &[Corner]) -> Vec<Corner> {
        let distances: Vec<f32> = corners.iter().map(|corner| self.distance(corner)).collect();
        if distances.iter().all(|&distance| distance >= 0.0) {
            return corners.to_vec();
        }
        let mut left = Vec::with_capacity(corners.len() + 1);
        let edges = if corners.len() == 2 { 1 } else { corners.len() };
        for place in 0..corners.len() {
            if distances[place] >= 0.0 {
                left.push(corners[place]);
            }
            let next = (place + 1) % corners.len();
            let is_crossed = (distances[place] >= 0.0) != (distances[next] >= 0.0);
            if place < edges && next != place && is_crossed {
                let part = distances[place] / (distances[place] - distances[next]);
                let mix = |a: f32, b: f32| a + (b - a) * part;
                let [a, b] = [corners[place], corners[next]];
                left.push(Corner {
                    place: core::array::from_fn(|axis| mix(a.place[axis], b.place[axis])),
                    weights: core::array::from_fn(|axis| mix(a.weights[axis], b.weights[axis])),
                });
            }
        }
        left
    }
}
