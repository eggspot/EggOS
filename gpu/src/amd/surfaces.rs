//! The registers that say where colours, depths and stencils are drawn.

use super::formats::{depth_format, written_format};
use super::layout::{is_in_rows, own};
use super::words::{Drawing, Words, halves};
use crate::command::{Rendering, Target};
use crate::image::{Dimension, ImageView};
use eggos_shader_compiler::amd::Generation;

pub(super) const MOST_TARGETS: u16 = 8;

/// The kinds of images, by the hardware's numbers.
fn kind_of(view: &ImageView) -> u32 {
    match view.image.description.dimension {
        Dimension::Three => 2,
        _ => 1,
    }
}

fn last_layer(view: &ImageView, layers: u32) -> u32 {
    view.first_layer + layers.max(1).min(view.layers.max(1)) - 1
}

/// The size of the first level in texels of the view's own format.
fn first_size(view: &ImageView) -> [u32; 3] {
    let description = &view.image.description;
    match description.format.is_compressed() && !view.format.is_compressed() {
        true => description.level_blocks(0),
        false => description.level_size(0),
    }
}

fn info(place: u16, generation: Generation) -> Drawing {
    match generation {
        Generation::Gfx12 => Drawing::same(0x3B0 + place),
        _ => Drawing::same(0x31C + 15 * place),
    }
}

/// Has colour `place` go nowhere.
fn write_no_colour(words: &mut Words, place: u16) {
    let register = info(place, words.generation);
    words.drawing(register, &[0]);
}

fn write_colour(words: &mut Words, place: u16, view: &ImageView, layers: u32) {
    let generation = words.generation;
    let Some(format) = written_format(view.format, generation) else {
        return write_no_colour(words, place);
    };
    let image = &view.image;
    let layout = &image.layout;
    let [mut across, down, deep] = first_size(view);
    let has_rows = is_in_rows(layout);
    if has_rows && generation >= Generation::Gfx10_3 {
        across = layout.levels[0].row_bytes / view.format.bytes();
    }
    let slices = match image.description.dimension {
        Dimension::Three => deep,
        _ => image.description.layers,
    } - 1;
    let start = image.address + if has_rows { layout.levels[0].offset } else { 0 };
    let base = halves(start >> 8);
    let samples = image.description.samples.max(1).ilog2();
    let level = view.first_level;
    let most_level = image.description.levels - 1;
    let order = layout.own[own::ORDER] as u32;
    let (first, last) = (view.first_layer, last_layer(view, layers));
    let kind = kind_of(view);
    const UNORM: u32 = 0;
    const SNORM: u32 = 1;
    const SRGB: u32 = 6;
    const SIMPLE_FLOATS: u32 = 1 << 17;
    let is_clamped = matches!(format.numbers, UNORM | SNORM | SRGB);
    let common = format.numbers << 8
        | format.swap << 11
        | u32::from(is_clamped) << 15
        | u32::from(!format.is_blended) << 16
        | SIMPLE_FLOATS
        | u32::from(!is_clamped) << 18;
    let no_alpha = u32::from(format.has_no_alpha);
    let register = |offset: u16| Drawing::same(0x318 + 15 * place + offset);
    let further = |offset: u16| Drawing::same(offset + place);
    const LARGEST_BLOCKS: u32 = 2 << 2;
    const APART: u32 = 1 << 9;
    match generation {
        Generation::Gfx12 => {
            let register = |offset: u16| Drawing::same(0x318 + 9 * place + offset);
            const LARGEST_FRAGMENTS: u32 = 1 << 28;
            const LARGEST: u32 = 1 << 2 | 2 << 5;
            words.drawing(register(0), &[base[0], first | last << 14, level]);
            words.drawing(register(3), &[samples | no_alpha << 2]);
            let fragments = samples.min(3) << 29;
            words.drawing(register(4), &[LARGEST | LARGEST_FRAGMENTS | fragments]);
            let size = down - 1 | (across - 1) << 16;
            let more = slices | order << 15 | most_level << 19 | kind << 24;
            words.drawing(register(6), &[size, more]);
            words.drawing(further(0x390), &[base[1]]);
            words.drawing(info(place, generation), &[common | format.layout]);
        }
        Generation::Gfx9 => {
            let size = down - 1 | (across - 1) << 14 | most_level << 28;
            let view_word = first | last << 13 | level << 24;
            let own_info = common | format.layout << 2;
            const META_ALIGNED: u32 = 0b11 << 30;
            let shape = slices
                | samples << 12
                | samples << 15
                | no_alpha << 17
                | order << 18
                | order << 23
                | kind << 28
                | META_ALIGNED;
            words.drawing(
                register(0),
                &[base[0], base[1], size, view_word, own_info, shape],
            );
            let blocks = LARGEST_BLOCKS | APART;
            words.drawing(
                register(6),
                &[blocks, base[0], base[1], base[0], base[1], 0, 0, 0, 0],
            );
            let pitch = match has_rows {
                true => layout.levels[0].row_bytes / view.format.bytes() - 1,
                false => layout.own[own::PITCH] as u32,
            };
            words.drawing(further(0x1E8), &[pitch]);
        }
        _ => {
            let is_late = generation >= Generation::Gfx11;
            let size = down - 1 | (across - 1) << 14 | most_level << 28;
            let view_word = first | last << 13 | level << 26;
            words.drawing(register(0), &[base[0]]);
            words.drawing(register(3), &[view_word]);
            if is_late {
                words.drawing(register(4), &[common | format.layout]);
                words.drawing(register(5), &[samples | no_alpha << 2]);
                words.drawing(register(6), &[LARGEST_BLOCKS | APART]);
                words.drawing(register(13), &[0]);
            } else {
                words.drawing(register(4), &[common | format.layout << 2]);
                let own = samples << 12 | samples << 15 | no_alpha << 17;
                words.drawing(register(5), &[own]);
                words.drawing(register(6), &[LARGEST_BLOCKS | APART]);
                words.drawing(register(7), &[base[0], 0, base[0], 0, 0, 0, 0]);
                words.drawing(further(0x398), &[base[1]]);
                words.drawing(further(0x3A0), &[base[1]]);
            }
            words.drawing(further(0x390), &[base[1]]);
            words.drawing(further(0x3A8), &[0]);
            words.drawing(further(0x3B0), &[size]);
            const ALIGNED: u32 = 1 << 30;
            let earlier = if is_late { 0 } else { order << 19 | 1 << 26 };
            let more = slices | order << 14 | earlier | kind << 24 | ALIGNED;
            words.drawing(further(0x3B8), &[more]);
        }
    }
}

const NO_STENCIL_TILES: u32 = 1 << 29;

fn write_no_depth(words: &mut Words) {
    let register = match words.generation {
        Generation::Gfx9 => Drawing::same(0xE),
        _ => Drawing(0x10, 0x6),
    };
    words.drawing(register, &[0, 0]);
}

fn write_depth(words: &mut Words, depth: Option<&Target>, stencil: Option<&Target>, layers: u32) {
    let generation = words.generation;
    let Some(view) = depth.or(stencil).map(|target| &target.view) else {
        return write_no_depth(words);
    };
    let image = &view.image;
    let layout = &image.layout;
    let format = image.description.format;
    let Some((code, _, _)) = depth_format(format, generation) else {
        return write_no_depth(words);
    };
    let [across, down, _] = image.description.level_size(0);
    let samples = image.description.samples.max(1).ilog2();
    let most_level = image.description.levels - 1;
    let order = layout.own[own::ORDER] as u32;
    let stencil_order = layout.own[own::STENCIL_ORDER] as u32;
    let level = view.first_level;
    let (first, last) = (view.first_layer, last_layer(view, layers));
    let depth_start = image.address >> 8;
    let stencil_start = (image.address + layout.own[own::STENCIL_AT]) >> 8;
    let depth_code = if depth.is_some() { code } else { 0 };
    let has_stencil = u32::from(stencil.is_some() && format.has_stencil());
    let mut depth_info = depth_code | samples << 2 | order << 4;
    let mut stencil_info = has_stencil | stencil_order << 4 | NO_STENCIL_TILES;
    let [low, high] = halves(depth_start);
    let [stencil_low, stencil_high] = halves(stencil_start);
    match generation {
        Generation::Gfx12 => {
            depth_info |= most_level << 15;
            words.drawing(Drawing::same(1), &[first | last << 16, level << 26]);
            let size = across - 1 | (down - 1) << 16;
            words.drawing(
                Drawing::same(5),
                &[
                    size,
                    depth_info,
                    stencil_info,
                    low,
                    high,
                    low,
                    high,
                    stencil_low,
                    stencil_high,
                    stencil_low,
                    stencil_high,
                ],
            );
        }
        Generation::Gfx9 => {
            depth_info |= most_level << 16;
            words.drawing(Drawing::same(2), &[first | last << 13 | level << 26]);
            words.drawing(Drawing::same(5), &[0, 0, across - 1 | (down - 1) << 16]);
            words.drawing(
                Drawing::same(0xE),
                &[
                    depth_info,
                    stencil_info,
                    low,
                    high,
                    stencil_low,
                    stencil_high,
                    low,
                    high,
                    stencil_low,
                    stencil_high,
                ],
            );
            let pitches = [own::PITCH, own::STENCIL_PITCH].map(|place| layout.own[place] as u32);
            words.drawing(Drawing::same(0x1A), &pitches);
        }
        _ => {
            depth_info |= most_level << 16;
            if generation >= Generation::Gfx11 {
                const WHOLE_LINES: u32 = 1 << 20;
                depth_info |= WHOLE_LINES;
                stencil_info |= WHOLE_LINES;
            }
            let layers = first & 0x7FF
                | (last & 0x7FF) << 13
                | (first >> 11) << 11
                | (last >> 11) << 30
                | level << 26;
            words.drawing(Drawing::same(2), &[layers]);
            words.drawing(Drawing::same(5), &[0]);
            words.drawing(Drawing::same(7), &[across - 1 | (down - 1) << 16]);
            words.drawing(
                Drawing::same(0x10),
                &[depth_info, stencil_info, low, stencil_low, low, stencil_low],
            );
            words.drawing(
                Drawing::same(0x1A),
                &[high, stencil_high, high, stencil_high, 0],
            );
        }
    }
}

/// Points the drawing engine at the targets.
pub(super) fn write_targets(words: &mut Words, rendering: &Rendering) {
    for place in 0..MOST_TARGETS {
        let target = rendering.colours.get(usize::from(place));
        match target.and_then(Option::as_ref) {
            Some(target) => write_colour(words, place, &target.view, rendering.layers),
            None => write_no_colour(words, place),
        }
    }
    let [depth, stencil] = [&rendering.depth, &rendering.stencil].map(Option::as_ref);
    write_depth(words, depth, stencil, rendering.layers);
}

/// The drawing state that no command here changes, for the start of every list.
pub(super) fn write_start(words: &mut Words, tile_steering: u32) {
    let generation = words.generation;
    let is_twelve = generation == Generation::Gfx12;
    let is_late = generation >= Generation::Gfx11;
    const EVERYWHERE: u32 = 0xFFFF;
    const LARGEST_SIDE: u32 = 16384;
    let whole = LARGEST_SIDE | LARGEST_SIDE << 16;
    let no_offset: u32 = if is_twelve { 0 } else { 1 << 31 };
    let mut set = |place: Drawing, values: &[u32]| words.drawing(place, values);
    set(Drawing::same(0x80), &[0, no_offset, whole, EVERYWHERE]);
    set(Drawing::same(0x8C), &[0xAAAA_AAAA, 0]);
    set(Drawing::same(0x90), &[no_offset, whole]);
    set(Drawing(0xC, 0x60), &[0, whole]);
    set(Drawing::same(0x103), &[u32::MAX]);
    set(Drawing::same(0x1D5), &[0, 0]);
    set(Drawing::same(0x1D8), &[0; 8]);
    set(Drawing::same(0x208), &[0]);
    set(Drawing::same(0x20B), &[0, 1]);
    set(Drawing::same(0x20F), &[0]);
    set(Drawing::same(0x283), &[0]);
    const LARGEST_POINT: u32 = 0xFFFF;
    const POINT: u32 = 8 | 8 << 16;
    set(Drawing::same(0x280), &[POINT, LARGEST_POINT << 16]);
    set(Drawing::same(0x2AF), &[0]);
    set(Drawing::same(0x2CE), &[1]);
    set(Drawing(0x2E4, 0x2CF), &[0]);
    set(Drawing(0x2A6, 0x2A8), &[0]);
    set(Drawing(0x2AD, 0x2A7), &[0]);
    const CENTRES: u32 = 1;
    const TO_EVEN: u32 = 2 << 1;
    const IN_256THS: u32 = 5 << 3;
    set(Drawing::same(0x2F9), &[CENTRES | TO_EVEN | IN_256THS]);
    const NO_BINS: u32 = 1 << 18;
    let binning = if generation == Generation::Gfx9 { 3 } else { 2 };
    set(Drawing::same(0x311), &[binning | NO_BINS, 0]);
    const ONLY_COVERED: u32 = 1 << 20;
    set(Drawing(0x313, 0x315), &[ONLY_COVERED]);
    const MOST_FREED: u32 = 0x200;
    set(Drawing::same(0x314), &[MOST_FREED]);
    set(Drawing(0x310, 0x316), &[0]);
    set(Drawing(0, 0), &[0]);
    set(Drawing::same(3), &[0, 0]);
    const EVERY_SCALE: u32 = 0x3F;
    const HAS_RECIPROCAL: u32 = 1 << 10;
    set(Drawing(0x206, 0x205), &[EVERY_SCALE | HAS_RECIPROCAL]);
    if generation >= Generation::Gfx10_3 {
        const REUSED: u32 = 30 << 2;
        set(Drawing::same(0x20E), &[REUSED]);
        set(Drawing::same(0x212), &[0]);
        set(Drawing::same(0x1D4), &[0]);
    } else {
        set(Drawing::same(0x20E), &[0]);
    }
    if generation != Generation::Gfx9 {
        set(Drawing::same(0x104), &[0]);
        set(Drawing::same(0x210), &[0]);
    }
    if !is_twelve {
        const COMBINES: u32 = 4 << 2;
        set(Drawing::same(0x109), &[COMBINES]);
        set(Drawing::same(0xA), &[0, 0]);
    }
    if !is_late {
        const REUSE: u32 = 30;
        const FREES_AFTER: u32 = 16;
        set(Drawing::same(0x290), &[0]);
        set(Drawing::same(0x2AB), &[1]);
        set(Drawing::same(0x2E5), &[0, 0]);
        set(Drawing::same(0x316), &[REUSE, FREES_AFTER]);
    }
    if matches!(generation, Generation::Gfx10) {
        set(Drawing::same(0xD7), &[tile_steering]);
    }
    if !is_twelve && generation != Generation::Gfx9 {
        set(Drawing::same(0x1F), &[0]);
    }
    if is_late {
        set(Drawing::same(0xF4), &[0]);
    }
    if is_twelve {
        const SLOWEST: u32 = 0x800;
        set(Drawing::same(0x10), &[0]);
        set(Drawing::same(0x12), &[0]);
        set(Drawing::same(0x19), &[0, 0]);
        set(Drawing::same(0x1B9), &[0]);
        set(Drawing::same(0x2E5), &[0, 0]);
        set(Drawing::same(0x2ED), &[SLOWEST]);
        set(Drawing::same(0x2EF), &[0, 0]);
        set(Drawing::same(0x3C0), &[0; 8]);
    }
    if generation == Generation::Gfx9 {
        const LARGEST_GROUP: u32 = 127;
        const SWITCHES_AT_END: u32 = 1 << 17 | 1 << 20;
        const PACKS_INSTANCES: u32 = 0b11 << 21;
        words.shared(0x248, &[u32::MAX, 0, 0]);
        let groups = LARGEST_GROUP | SWITCHES_AT_END | PACKS_INSTANCES;
        words.shared_by_index(0x258, 4, groups);
        return;
    }
    words.shared(0x249, &[0, 0]);
    words.shared(0x259, &[u32::MAX]);
    words.shared(0x25F, &[0]);
    words.shared(if is_twelve { 0x260 } else { 0x262 }, &[0]);
    if !is_late {
        const GROUP: u32 = 128;
        words.shared(0x25B, &[GROUP]);
    }
    if !is_twelve {
        const SHARES: u32 = 1;
        const LINES: u32 = 127 << 1;
        words.shared(0x260, &[SHARES | LINES]);
    }
}
