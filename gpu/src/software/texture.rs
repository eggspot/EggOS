//! Reads and filters images as Vulkan and Direct3D say a GPU does.

use crate::format::{Coding, Format};
use crate::image::{
    Aspect, Beyond, BorderColour, Dimension, Filter, ImageView, Reduction, Sampler, Source,
    ViewShape,
};
use crate::texel::{self, MOST_IN_BLOCK, Texel};
use alloc::vec::Vec;
use eggos_shader_compiler::evaluate::{LevelAt, SampleRequest, TexelRequest};
use eggos_shader_compiler::ir::SampleKind;

const ONE: u32 = 0x3F80_0000;

/// Copies `bytes` from the GPU's address, which is the program's own, or zeros from none.
pub(super) fn read_bytes(address: u64, bytes: &mut [u8]) {
    if address == 0 {
        bytes.fill(0);
        return;
    }
    // SAFETY: the address is in memory the program bound, inside bounds that were checked.
    unsafe {
        core::ptr::copy_nonoverlapping(address as *const u8, bytes.as_mut_ptr(), bytes.len());
    }
}

pub(super) fn write_bytes(address: u64, bytes: &[u8]) {
    if address == 0 {
        return;
    }
    // SAFETY: as for `read_bytes`, the other way.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), address as *mut u8, bytes.len());
    }
}

/// Where a texel, or its block, starts, and which of the block it is. `slice` is a slice of a
/// depth, or a layer.
fn texel_place(
    view: &ImageView,
    level: u32,
    [x, y]: [u32; 2],
    slice: u32,
    sample: u32,
) -> (u64, usize) {
    let image = &view.image;
    let format = image.description.format;
    let [across, down] = view.format.layout().block;
    let block = [x / across, y / down];
    let is_deep = image.description.dimension == Dimension::Three;
    let (layer, deep) = if is_deep { (0, slice) } else { (slice, 0) };
    let samples = image.description.samples.max(1);
    let bytes = format.bytes() * samples;
    let offset = image
        .layout
        .block_offset(level, layer, [block[0], block[1], deep], bytes);
    let own = image.address + offset + u64::from(sample.min(samples - 1) * format.bytes());
    (own, (y % down * across + x % across) as usize)
}

/// The numbers of a texel as the view's format and aspect have them, before its sources.
pub(super) fn read_raw(
    view: &ImageView,
    level: u32,
    place: [u32; 2],
    slice: u32,
    sample: u32,
) -> Texel {
    let (address, within) = texel_place(view, level, place, slice, sample);
    let mut bytes = [0; 16];
    let bytes = &mut bytes[..view.format.bytes() as usize];
    read_bytes(address, bytes);
    match (view.aspect, view.format.layout().coding) {
        (Aspect::Stencil, _) => [texel::decode_stencil(view.format, bytes), 0, 0, 1],
        (_, Coding::Blocks(_)) => {
            let mut texels = [[0; 4]; MOST_IN_BLOCK];
            texel::decode_block(view.format, bytes, &mut texels);
            texels[within]
        }
        _ => texel::decode(view.format, bytes),
    }
}

/// Changes a texel, or only its stencil.
pub(super) fn write_raw(view: &ImageView, place: [u32; 2], slice: u32, sample: u32, own: Texel) {
    let (address, _) = texel_place(view, view.first_level, place, slice, sample);
    let mut bytes = [0; 16];
    let bytes = &mut bytes[..view.format.bytes() as usize];
    if view.format.is_depth_or_stencil() {
        read_bytes(address, bytes);
    }
    match view.aspect {
        Aspect::Stencil => texel::encode_stencil(view.format, own[0] as u8, 0xFF, bytes),
        _ => texel::encode(view.format, own, bytes),
    }
    write_bytes(address, bytes);
}

/// Has each channel come from where the view says.
pub(super) fn with_sources(view: &ImageView, own: Texel) -> Texel {
    let one = match view.format.is_whole() || view.aspect == Aspect::Stencil {
        true => 1,
        false => ONE,
    };
    view.sources.map(|source| match source {
        Source::Red => own[0],
        Source::Green => own[1],
        Source::Blue => own[2],
        Source::Alpha => own[3],
        Source::Zero => 0,
        Source::One => one,
    })
}

/// Which texel a whole number along a side of `size` texels means, or none beyond a border.
fn wrapped(place: i64, size: u32, beyond: Beyond) -> Option<u32> {
    let size = i64::from(size);
    let own = match beyond {
        Beyond::Repeat => place.rem_euclid(size),
        Beyond::RepeatMirrored => {
            let twice = place.rem_euclid(2 * size);
            twice.min(2 * size - 1 - twice)
        }
        Beyond::Side => place.clamp(0, size - 1),
        Beyond::MirroredOnce => {
            let own = if place < 0 { -1 - place } else { place };
            own.min(size - 1)
        }
        Beyond::Border | Beyond::SideAndBorder => {
            if !(0..size).contains(&place) {
                return None;
            }
            place
        }
    };
    Some(own as u32)
}

/// A place on an image that is about to be read: its texels' coordinates and its layer.
#[derive(Clone, Copy)]
struct Spot {
    /// From zero to one, or in texels.
    place: [f32; 3],
    layer: u32,
    offset: [i32; 3],
}

/// Which side of a cube a direction goes through, and where.
fn cube_side([x, y, z]: [f32; 3]) -> (u32, [f32; 2]) {
    let [across, up, ahead] = [x.abs(), y.abs(), z.abs()];
    let (side, main, right, down) = if ahead >= across && ahead >= up {
        if z >= 0.0 {
            (4, ahead, x, -y)
        } else {
            (5, ahead, -x, -y)
        }
    } else if up >= across {
        if y >= 0.0 {
            (2, up, x, z)
        } else {
            (3, up, x, -z)
        }
    } else if x >= 0.0 {
        (0, across, -z, -y)
    } else {
        (1, across, z, -y)
    };
    (
        side,
        [(right / main + 1.0) / 2.0, (down / main + 1.0) / 2.0],
    )
}

/// The direction of a texel of a cube's side, also of one beyond the side.
fn cube_direction(side: u32, [x, y]: [f32; 2]) -> [f32; 3] {
    let [right, down] = [x * 2.0 - 1.0, y * 2.0 - 1.0];
    match side {
        0 => [1.0, -down, -right],
        1 => [-1.0, -down, right],
        2 => [right, 1.0, down],
        3 => [right, -1.0, -down],
        4 => [right, -down, 1.0],
        _ => [-right, -down, -1.0],
    }
}

/// How one level is filtered: the texels and how much each counts.
struct Reader<'a> {
    view: &'a ImageView,
    sampler: &'a Sampler,
    compare: Option<f32>,
}

fn is_float(view: &ImageView) -> bool {
    !view.format.is_whole() && view.aspect != Aspect::Stencil
}

impl Reader<'_> {
    fn border(&self) -> Texel {
        let one = if is_float(self.view) { ONE } else { 1 };
        match self.sampler.border {
            BorderColour::Transparent => [0; 4],
            BorderColour::Black => [0, 0, 0, one],
            BorderColour::White => [one; 4],
            BorderColour::Own(own) => own,
        }
    }

    /// The texel at whole coordinates of a level, compared where there is something to compare
    /// it with.
    fn texel(&self, level: u32, place: [i64; 3], layer: u32) -> Texel {
        let [width, height, depth] = self.level_size(level);
        let [across, down, deep] = self.sampler.beyond;
        let is_cube = self.view.shape == ViewShape::Cube;
        let own = if is_cube {
            Some(self.cube_texel(level, [place[0], place[1]], [width, height], layer))
        } else {
            let column = wrapped(place[0], width, across);
            let row = match self.view.shape {
                ViewShape::One => Some(0),
                _ => wrapped(place[1], height, down),
            };
            let slice = match self.view.shape {
                ViewShape::Three => wrapped(place[2], depth, deep),
                _ => Some(self.view.first_layer + layer),
            };
            match (column, row, slice) {
                (Some(column), Some(row), Some(slice)) => {
                    Some(read_raw(self.view, level, [column, row], slice, 0))
                }
                _ => None,
            }
        };
        let own = match own {
            Some(own) => with_sources(self.view, own),
            None => self.border(),
        };
        self.compared(own)
    }

    fn compared(&self, own: Texel) -> Texel {
        let (Some(reference), Some(compare)) = (self.compare, self.sampler.compare) else {
            return own;
        };
        let reference = match self.view.image.description.format.layout().numbers {
            crate::format::Numbers::Unorm => reference.clamp(0.0, 1.0),
            _ => reference,
        };
        let passes = compare.passes(reference, f32::from_bits(own[0]));
        let result = if passes { ONE } else { 0 };
        [result, 0, 0, ONE]
    }

    /// A texel of a cube's side, or of the one beside it.
    fn cube_texel(&self, level: u32, [x, y]: [i64; 2], size: [u32; 2], layer: u32) -> Texel {
        let [width, height] = size.map(i64::from);
        let (cube, side) = (layer / 6, layer % 6);
        let is_inside = (0..width).contains(&x) && (0..height).contains(&y);
        let (side, column, row) = if is_inside || !self.sampler.is_seamless {
            (side, x.clamp(0, width - 1), y.clamp(0, height - 1))
        } else {
            let middle = |along: i64, size: i64| (along as f32 + 0.5) / size as f32;
            let direction = cube_direction(side, [middle(x, width), middle(y, height)]);
            let (side, place) = cube_side(direction);
            let along = |part: f32, size: i64| ((part * size as f32) as i64).clamp(0, size - 1);
            (side, along(place[0], width), along(place[1], height))
        };
        let slice = self.view.first_layer + cube * 6 + side;
        read_raw(self.view, level, [column as u32, row as u32], slice, 0)
    }

    fn level_size(&self, level: u32) -> [u32; 3] {
        self.view.image.description.level_size(level)
    }

    /// The coordinates in texels of a level.
    fn in_texels(&self, level: u32, spot: &Spot) -> [f32; 3] {
        let size = self.level_size(level);
        [0, 1, 2].map(|axis: usize| {
            let own = spot.place[axis];
            let scaled = match self.sampler.counts_texels {
                true => own,
                false => own * size[axis] as f32,
            };
            let own = scaled + spot.offset[axis] as f32;
            match self.sampler.beyond[axis] {
                Beyond::SideAndBorder => own.clamp(-0.5, size[axis] as f32 + 0.5),
                _ => own,
            }
        })
    }

    /// The four texels that a linear filter takes across and down, from the lower left on the
    /// way round.
    fn gathered(&self, level: u32, spot: &Spot) -> [Texel; 4] {
        let place = self.in_texels(level, spot);
        let first = [0, 1].map(|axis: usize| floor(place[axis] - 0.5));
        [[0, 1], [1, 1], [1, 0], [0, 0]].map(|[right, below]| {
            let own = [first[0] + right, first[1] + below, 0];
            self.texel(level, own, spot.layer)
        })
    }

    fn at_level(&self, level: u32, filter: Filter, spot: &Spot) -> Texel {
        let place = self.in_texels(level, spot);
        if filter == Filter::Nearest {
            return self.texel(level, place.map(floor), spot.layer);
        }
        let axes = match self.view.shape {
            ViewShape::One => 1,
            ViewShape::Two | ViewShape::Cube => 2,
            ViewShape::Three => 3,
        };
        let mut first = [0; 3];
        let mut part = [0.0f32; 3];
        for axis in 0..axes {
            let own = place[axis] - 0.5;
            first[axis] = floor(own);
            part[axis] = own - first[axis] as f32;
        }
        let mut whole = Mixer::new(self.sampler.reduction);
        for corner in 0..1usize << axes {
            let mut weight = 1.0;
            let mut own = first;
            for axis in 0..axes {
                let is_far = corner >> axis & 1 != 0;
                own[axis] += i64::from(is_far);
                weight *= if is_far { part[axis] } else { 1.0 - part[axis] };
            }
            if weight > 0.0 {
                whole.add(self.texel(level, own, spot.layer), weight);
            }
        }
        whole.finish()
    }

    /// Filters between levels.
    fn at_levels(&self, level: f32, filter: Filter, spot: &Spot) -> Texel {
        let last = self.view.levels.saturating_sub(1);
        let level = level.clamp(0.0, last as f32);
        let first = self.view.first_level;
        if self.sampler.between_levels == Filter::Nearest || last == 0 {
            let own = (level + 0.5) as u32;
            return self.at_level(first + own.min(last), filter, spot);
        }
        let lower = level as u32;
        let part = level - lower as f32;
        let mut whole = Mixer::new(self.sampler.reduction);
        whole.add(self.at_level(first + lower, filter, spot), 1.0 - part);
        if part > 0.0 {
            let upper = (lower + 1).min(last);
            whole.add(self.at_level(first + upper, filter, spot), part);
        }
        whole.finish()
    }
}

/// A sum of texels, or the least or the greatest of each channel.
struct Mixer {
    reduction: Reduction,
    channels: [f32; 4],
    is_empty: bool,
}

impl Mixer {
    const fn new(reduction: Reduction) -> Self {
        Self {
            reduction,
            channels: [0.0; 4],
            is_empty: true,
        }
    }

    fn add(&mut self, own: Texel, weight: f32) {
        for (channel, own) in self.channels.iter_mut().zip(own) {
            let own = f32::from_bits(own);
            *channel = match self.reduction {
                Reduction::Average => *channel + own * weight,
                _ if self.is_empty => own,
                Reduction::Least => channel.min(own),
                Reduction::Most => channel.max(own),
            };
        }
        self.is_empty = false;
    }

    fn finish(self) -> Texel {
        self.channels.map(f32::to_bits)
    }
}

fn floor(value: f32) -> i64 {
    eggos_math::floor(f64::from(value)) as i64
}

/// How a pixel lies on an image: the level where it is as large as a texel, how many places
/// along its longer side are taken, and that side.
struct Footprint {
    level: f32,
    samples: u32,
    along: [f32; 3],
}

fn footprint(view: &ImageView, sampler: &Sampler, across: [f32; 3], down: [f32; 3]) -> Footprint {
    let size = view.image.description.level_size(view.first_level);
    let length = |change: [f32; 3]| {
        let sum: f32 = (0..3)
            .map(|axis| {
                let scaled = match sampler.counts_texels {
                    true => change[axis],
                    false => change[axis] * size[axis] as f32,
                };
                scaled * scaled
            })
            .sum();
        eggos_math::sqrt(f64::from(sum)) as f32
    };
    let [first, second] = [length(across), length(down)];
    let (longer, shorter, along) = match first >= second {
        true => (first, second, across),
        false => (second, first, down),
    };
    let most = sampler.anisotropy.max(1) as f32;
    let samples = match shorter > 0.0 {
        true => (longer / shorter).min(most),
        false if longer > 0.0 => most,
        false => 1.0,
    };
    let samples = eggos_math::ceil(f64::from(samples)).max(1.0) as f32;
    Footprint {
        level: eggos_math::log2(f64::from(longer / samples)) as f32,
        samples: samples as u32,
        along,
    }
}

/// Turns the changes of a direction into those on the cube's side it goes through.
fn cube_changes(direction: [f32; 3], change: [f32; 3]) -> [f32; 3] {
    let (side, here) = cube_side(direction);
    let moved = [0, 1, 2].map(|axis: usize| direction[axis] + change[axis]);
    let main = match side {
        0 | 1 => moved[0],
        2 | 3 => moved[1],
        _ => moved[2],
    };
    let sign = if side % 2 == 0 { 1.0 } else { -1.0 };
    let reach = (main * sign).max(f32::MIN_POSITIVE);
    let [x, y, z] = moved.map(|axis| axis / reach);
    let [right, below] = match side {
        0 => [-z, -y],
        1 => [z, -y],
        2 => [x, z],
        3 => [x, -z],
        4 => [x, -y],
        _ => [-x, -y],
    };
    [
        (right + 1.0) / 2.0 - here[0],
        (below + 1.0) / 2.0 - here[1],
        0.0,
    ]
}

/// Answers a shader's read of a sampled image: four channels, then whether the texel is there.
pub(super) fn sample(view: &ImageView, sampler: &Sampler, request: &SampleRequest) -> [u32; 5] {
    let with_presence = |own: Texel| [own[0], own[1], own[2], own[3], 1];
    let own_axes = match view.shape {
        ViewShape::One => 1,
        ViewShape::Two => 2,
        ViewShape::Three | ViewShape::Cube => 3,
    };
    if request.kind == SampleKind::Fetch {
        return with_presence(fetch(view, request, own_axes));
    }
    let mut spot = Spot {
        place: [0.0; 3],
        layer: 0,
        offset: request.offset,
    };
    spot.place[..own_axes].copy_from_slice(&request.place[..own_axes]);
    let direction = spot.place;
    if view.shape == ViewShape::Cube {
        let (side, place) = cube_side(direction);
        spot.place = [place[0], place[1], 0.0];
        spot.layer = side;
    }
    if view.is_arrayed && request.kind != SampleKind::QueryLevel {
        let each = if view.shape == ViewShape::Cube { 6 } else { 1 };
        let last = (view.layers / each).saturating_sub(1);
        let own = eggos_math::rint(f64::from(request.place[own_axes])).max(0.0) as u32;
        spot.layer += own.min(last) * each;
    }
    let reader = Reader {
        view,
        sampler,
        compare: request.compare,
    };
    let (chosen, footprint) = match request.level {
        LevelAt::Explicit(level) => (level, None),
        LevelAt::Change { across, down, bias } => {
            let changes = match view.shape {
                ViewShape::Cube => [across, down].map(|change| cube_changes(direction, change)),
                _ => [across, down],
            };
            let own = footprint(view, sampler, changes[0], changes[1]);
            (own.level + bias, Some(own))
        }
    };
    let biased = chosen + sampler.level_bias.get();
    let least = sampler
        .least_level
        .get()
        .max(request.least_level)
        .max(view.least_level.get());
    let level = biased.min(sampler.most_level.get()).max(least);
    if request.kind == SampleKind::QueryLevel {
        let last = view.levels.saturating_sub(1) as f32;
        let mut clamped = level.clamp(0.0, last);
        if sampler.between_levels == Filter::Nearest {
            clamped = eggos_math::floor(f64::from(clamped) + 0.5) as f32;
        }
        return with_presence([clamped.to_bits(), chosen.to_bits(), 0, 0]);
    }
    if let SampleKind::Gather(channel) = request.kind {
        let own = reader.gathered(view.first_level, &spot);
        let channel = if request.compare.is_some() {
            0
        } else {
            usize::from(channel)
        };
        return with_presence(own.map(|texel| texel[channel]));
    }
    let filter = if level <= 0.0 {
        sampler.larger
    } else {
        sampler.smaller
    };
    let level = if sampler.has_no_levels { 0.0 } else { level };
    let steps = footprint.as_ref().map_or(1, |own| own.samples);
    if steps <= 1 || filter == Filter::Nearest && sampler.anisotropy <= 1 {
        return with_presence(reader.at_levels(level, filter, &spot));
    }
    let along = footprint.map_or([0.0; 3], |own| own.along);
    let mut whole = Mixer::new(sampler.reduction);
    for step in 0..steps {
        let part = (step as f32 + 0.5) / steps as f32 - 0.5;
        let mut own = spot;
        for (place, along) in own.place.iter_mut().zip(along) {
            *place += along * part;
        }
        whole.add(reader.at_levels(level, filter, &own), 1.0 / steps as f32);
    }
    with_presence(whole.finish())
}

fn fetch(view: &ImageView, request: &SampleRequest, axes: usize) -> Texel {
    let level = match request.level {
        LevelAt::Explicit(level) => level.max(0.0) as u32,
        LevelAt::Change { .. } => 0,
    };
    let mut place = [0i64; 3];
    for axis in 0..axes.min(3) {
        place[axis] = i64::from(request.texel[axis]) + i64::from(request.offset[axis]);
    }
    let layer = if view.is_arrayed {
        request.texel[axes]
    } else {
        0
    };
    read_checked(view, level, place, layer, request.sample)
        .map_or([0; 4], |own| with_sources(view, own))
}

/// The texel at a place, or none where there is nothing.
fn read_checked(
    view: &ImageView,
    level: u32,
    place: [i64; 3],
    layer: i32,
    sample: u32,
) -> Option<Texel> {
    if level >= view.levels {
        return None;
    }
    let level = view.first_level + level;
    let [column, row, slice] = checked_place(view, level, place, layer)?;
    Some(read_raw(view, level, [column, row], slice, sample))
}

/// A texel's column, row and slice or layer, if it is in the view.
fn checked_place(view: &ImageView, level: u32, place: [i64; 3], layer: i32) -> Option<[u32; 3]> {
    let own = &view.image.description;
    let size = match own.format.is_compressed() && !view.format.is_compressed() {
        true => own.level_blocks(level),
        false => own.level_size(level),
    };
    let along = |axis: usize| {
        let own = u32::try_from(place[axis]).ok()?;
        (own < size[axis]).then_some(own)
    };
    let column = along(0)?;
    let row = if view.shape == ViewShape::One {
        0
    } else {
        along(1)?
    };
    let slice = match view.shape {
        ViewShape::Three => along(2)?,
        _ => {
            let layer = u32::try_from(layer).ok()?;
            (layer < view.layers).then_some(view.first_layer + layer)?
        }
    };
    Some([column, row, slice])
}

/// The place a storage image's request means.
fn stored_place(view: &ImageView, request: &TexelRequest) -> Option<[u32; 3]> {
    let axes = match view.shape {
        ViewShape::One => 1,
        ViewShape::Two => 2,
        ViewShape::Three | ViewShape::Cube => 3,
    };
    let mut place = [0i64; 3];
    for (own, &given) in place.iter_mut().zip(&request.texel[..axes]) {
        *own = given.into();
    }
    let layer = match view.shape {
        ViewShape::Cube => request.texel[2],
        _ if view.is_arrayed => request.texel[axes],
        _ => 0,
    };
    checked_place(view, view.first_level, place, layer)
}

pub(super) fn load(view: &ImageView, request: &TexelRequest) -> Texel {
    match stored_place(view, request) {
        Some([column, row, slice]) => {
            let own = read_raw(view, view.first_level, [column, row], slice, request.sample);
            with_sources(view, own)
        }
        None => [0; 4],
    }
}

pub(super) fn store(view: &ImageView, request: &TexelRequest, own: Texel) {
    if let Some([column, row, slice]) = stored_place(view, request) {
        write_raw(view, [column, row], slice, request.sample, own);
    }
}

/// The texel of a buffer; none is zeros.
pub(super) fn load_from_buffer(address: u64, format: Format, texels: u32, place: i32) -> Texel {
    match u32::try_from(place) {
        Ok(place) if place < texels => {
            let mut bytes = [0; 16];
            let bytes = &mut bytes[..format.bytes() as usize];
            read_bytes(
                address + u64::from(place) * u64::from(format.bytes()),
                bytes,
            );
            texel::decode(format, bytes)
        }
        _ => [0; 4],
    }
}

pub(super) fn store_in_buffer(address: u64, format: Format, texels: u32, place: i32, own: Texel) {
    if let Ok(place) = u32::try_from(place)
        && place < texels
    {
        let mut bytes = [0; 16];
        let bytes = &mut bytes[..format.bytes() as usize];
        texel::encode(format, own, bytes);
        write_bytes(
            address + u64::from(place) * u64::from(format.bytes()),
            bytes,
        );
    }
}

/// Copies blocks of texels between an image and rows in memory.
pub(super) fn copy_rows(
    view: &ImageView,
    slice: u32,
    [x, y, width, height]: [u32; 4],
    rows: (u64, u32),
    is_to_image: bool,
) {
    let bytes = view.image.description.format.bytes();
    let [across, down] = view.image.description.format.layout().block;
    let mut line: Vec<u8> = alloc::vec![0; (width * bytes) as usize];
    for row in 0..height {
        let place = [x * across, (y + row) * down];
        let (own, _) = texel_place(view, view.first_level, place, slice, 0);
        let there = rows.0 + u64::from(row) * u64::from(rows.1);
        let (from, to) = if is_to_image {
            (there, own)
        } else {
            (own, there)
        };
        read_bytes(from, &mut line);
        write_bytes(to, &line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_beyond_the_sides() {
        let row = |beyond: Beyond| [-3, -1, 0, 3, 4, 6].map(|place| wrapped(place, 4, beyond));
        let some = |own: [u32; 6]| own.map(Some);
        assert_eq!(row(Beyond::Repeat), some([1, 3, 0, 3, 0, 2]));
        assert_eq!(row(Beyond::RepeatMirrored), some([2, 0, 0, 3, 3, 1]));
        assert_eq!(row(Beyond::Side), some([0, 0, 0, 3, 3, 3]));
        assert_eq!(row(Beyond::MirroredOnce), some([2, 0, 0, 3, 3, 3]));
        assert_eq!(row(Beyond::Border)[..3], [None, None, Some(0)]);
    }

    #[test]
    fn a_direction_and_its_place_on_a_cube_agree() {
        for side in 0..6 {
            for place in [[0.5, 0.5], [0.1, 0.8], [0.9, 0.3]] {
                let (back, own) = cube_side(cube_direction(side, place));
                assert_eq!(back, side);
                assert!((own[0] - place[0]).abs() < 1e-6);
                assert!((own[1] - place[1]).abs() < 1e-6);
            }
        }
    }
}
