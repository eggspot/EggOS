//! NVIDIA's display mode setting through its channels (D530), Ampere's and Ada's NVDisplay: the
//! core channel takes the SOR's owner and protocol, window 0's owner and usage bounds, and head
//! 0's output resource, pixel clock, raster and viewport; window 0's channel takes the surface:
//! its size, pixel format, pitch, its context DMA (by handle) and its place. A context DMA is
//! five words in the display's instance memory (flags, start and limit in 256-byte units) named
//! by a hash table entry there: the handle, and a context holding the channel, the object's
//! offset and the client. A DisplayPort stream's watermark and blank symbols follow NVIDIA's
//! formulas for single-stream transport. Methods and fields are from NVIDIA's MIT-licensed
//! `clc67d.h` and `clc67e.h`; the rest as nouveau's MIT-licensed display code does it
//! (`NVIDIA-NOTICE.md`).
//!
//! Part 4 (D792): any head (its window is `2 × head`, scaled from the surface to the head's
//! raster), flips (the window's offset in 256-byte units and its update) that write a 16-byte
//! notifier whose status turns to finished once the new surface is shown, and the cursor: the
//! core channel takes its image (64×64 A8R8G8B8 behind its own context DMA, blended with
//! straight alpha), and the head's cursor channel, which takes methods written straight into
//! its user area (`clc67a.h`), its position.

use crate::edid::Timing;
use alloc::vec::Vec;

/// The bytes of the display's hash table, at the start of its instance memory.
pub const HASH_TABLE_BYTES: u32 = 0x2000;
/// Where the surface's context DMA goes in the instance memory.
pub const CONTEXT_DMA_OFFSET: u32 = HASH_TABLE_BYTES;
/// The handle the surface's context DMA is known by.
pub const SURFACE_HANDLE: u32 = 0xfb00_0001;
/// Window 0's channel id among the display's channels (the core's is 0).
pub const WINDOW_CHANNEL: u32 = 1;
/// Window 0's channel PUT register in BAR 0; its GET register follows it.
pub const WINDOW_PUT: usize = 0x69_0000;
/// Window 0's channel GET register in BAR 0.
pub const WINDOW_GET: usize = 0x69_0004;
/// The handle of the flip notifiers' context DMA.
pub const NOTIFIER_HANDLE: u32 = 0xfb00_0002;
/// The handle of the cursor image's context DMA.
pub const CURSOR_HANDLE: u32 = 0xfb00_0003;
/// Where the notifiers' and the cursor's context DMAs go in the instance memory.
pub const NOTIFIER_DMA_OFFSET: u32 = CONTEXT_DMA_OFFSET + 0x20;
pub const CURSOR_DMA_OFFSET: u32 = CONTEXT_DMA_OFFSET + 0x40;
/// The core channel's id among the display's channels.
pub const CORE_CHANNEL: u32 = 0;
/// The bytes of one window's flip notifier.
pub const NOTIFIER_BYTES: u32 = 16;
/// The cursor's side in pixels and its image's bytes (A8R8G8B8).
pub const CURSOR_SIDE: u32 = 64;
pub const CURSOR_BYTES: u32 = CURSOR_SIDE * CURSOR_SIDE * 4;
/// The word that sends a DMA channel back to its push buffer's start.
pub const JUMP_TO_START: u32 = 0x2000_0000;
/// The cursor channel's free-space register, its position and its update, in its user area.
pub const CURSOR_FREE: usize = 0x0008;
pub const CURSOR_POINT: usize = 0x0208;
pub const CURSOR_UPDATE: usize = 0x0200;

const HASH_BITS: u32 = 10;
const USER_AREA_BYTES: usize = 0x1000;
const CURSOR_FIRST_USER_AREA: usize = 72;
const WINDOW_STRIDE: u32 = 0x80;
const HEAD_STRIDE: u32 = 0x400;
const WINDOW_NOTIFIER_DMA: u32 = 0x021c;
const WINDOW_NOTIFIER_CONTROL: u32 = 0x0220;
const NOTIFIER_UNIT_SHIFT: u32 = 4;
const NOTIFIER_STATUS_SHIFT: u32 = 30;
const NOTIFIER_FINISHED: u32 = 2;
const SURFACE_UNIT_SHIFT: u32 = 8;
const HEAD_CURSOR_DMA: u32 = 0x2088;
const HEAD_CURSOR_OFFSET: u32 = 0x2090;
const HEAD_CURSOR_CONTROL: u32 = 0x209c;
const CURSOR_ENABLE: u32 = 1 << 31;
const CURSOR_FORMAT_A8R8G8B8: u32 = 0xcf;
const CURSOR_SIZE_64: u32 = 1 << 8;
const CURSOR_HOT_X_SHIFT: u32 = 12;
const CURSOR_HOT_Y_SHIFT: u32 = 20;
const CURSOR_STRAIGHT_ALPHA: u32 = 0xff | 5 << 8 | 7 << 12;
const CORE_UPDATE: u32 = 0x0200;
const SOR_CONTROL: u32 = 0x0300;
const SOR_STRIDE: u32 = 0x20;
const WINDOW_CONTROL: u32 = 0x1000;
const WINDOW_USAGE_BOUNDS: u32 = 0x1010;
const HEAD_OUTPUT_RESOURCE: u32 = 0x2004;
const HEAD_PIXEL_CLOCK: u32 = 0x200c;
const HEAD_PIXEL_CLOCK_MAX: u32 = 0x2028;
const HEAD_USAGE_BOUNDS: u32 = 0x2030;
const HEAD_VIEWPORT_POINT_IN: u32 = 0x2048;
const HEAD_VIEWPORT_SIZE_OUT: u32 = 0x2058;
const HEAD_RASTER: u32 = 0x2064;
const WINDOW_UPDATE: u32 = 0x0200;
const WINDOW_SIZE: u32 = 0x0224;
const WINDOW_CONTEXT_DMA: u32 = 0x0240;
const WINDOW_OFFSET: u32 = 0x0260;
const WINDOW_POINT_IN: u32 = 0x0290;
const WINDOW_SIZE_IN: u32 = 0x0298;
const WINDOW_SIZE_OUT: u32 = 0x02a4;
const WINDOW_PRESENT: u32 = 0x0308;
const PROTOCOL_DP_A: u32 = 0x8 << 8;
const PACKED_4_BYTES: u32 = 1 << 2;
const SCALER_TWO_TAPS: u32 = 1 << 20;
const OUTPUT_SCALER_TWO_TAPS: u32 = 1 << 12;
const HSYNC_NEGATIVE: u32 = 1 << 2;
const VSYNC_NEGATIVE: u32 = 1 << 3;
const DEPTH_24_444: u32 = 4 << 4;
const FORMAT_X8R8G8B8: u32 = 0xe6;
const PITCH_UNIT_SHIFT: u32 = 6;
const RELEASE_ELV: u32 = 1;
const FIELD_HIGH_SHIFT: u32 = 16;
const CONTEXT_CHANNEL_SHIFT: u32 = 25;
const CONTEXT_OFFSET_SHIFT: u32 = 9;
const CONTEXT_CLIENT_MASK: u32 = 0x3fff;
const DMA_VIDEO_MEMORY: u32 = 0x1;
const DMA_READ_WRITE: u32 = 0x4;
const METHOD_COUNT_SHIFT: u32 = 18;
const TRANSFER_UNIT: u64 = 64;
const PRECISION: u64 = 100_000;
const WATERMARK_ADJUST: u64 = 2;
const WATERMARK_LEAST: u32 = 20;
const WATERMARK_MOST: u32 = 39;
const BITS_PER_PIXEL: u64 = 24;

/// A run of methods for one channel.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Push {
    pub words: Vec<u32>,
}

impl Push {
    fn methods(&mut self, offset: u32, data: &[u32]) {
        self.words
            .push((data.len() as u32) << METHOD_COUNT_SHIFT | offset);
        self.words.extend_from_slice(data);
    }
}

fn pair(low: u32, high: u32) -> u32 {
    high << FIELD_HIGH_SHIFT | low
}

/// The head's raster for `timing`: its totals, the sync's end, the blank's end and start, each
/// counted from the sync's start (NVDisplay's order).
pub fn raster(timing: &Timing) -> [u32; 4] {
    let total = (
        timing.width + timing.horizontal_blank,
        timing.height + timing.vertical_blank,
    );
    let sync_end = (
        timing.horizontal_sync_width - 1,
        timing.vertical_sync_width - 1,
    );
    let blank_end = (
        total.0 - timing.width - timing.horizontal_sync_offset - 1,
        total.1 - timing.height - timing.vertical_sync_offset - 1,
    );
    let blank_start = (blank_end.0 + timing.width, blank_end.1 + timing.height);
    [
        pair(total.0, total.1),
        pair(sync_end.0, sync_end.1),
        pair(blank_end.0, blank_end.1),
        pair(blank_start.0, blank_start.1),
    ]
}

/// The window head `head` shows its surface in.
pub fn window_of(head: u32) -> u32 {
    2 * head
}

/// Window `window`'s channel id among the display's channels (the core's is 0).
pub fn window_channel(window: u32) -> u32 {
    1 + window
}

/// Window `window`'s channel PUT register in BAR 0; its GET register follows it.
pub fn window_put(window: u32) -> usize {
    WINDOW_PUT + window as usize * USER_AREA_BYTES
}

/// Head `head`'s cursor channel's user area in BAR 0, where its methods are written.
pub fn cursor_area(head: u32) -> usize {
    WINDOW_PUT + (CURSOR_FIRST_USER_AREA + head as usize) * USER_AREA_BYTES
}

/// The core channel's methods lighting head `head` at `timing` on SOR `sor` over DisplayPort,
/// its window owned by it with `surface` (width, height) wide lines, then the core's update.
pub fn core_methods(head: u32, sor: u32, timing: &Timing, surface: (u32, u32)) -> Push {
    let mut push = Push::default();
    let polarity = if timing.horizontal_sync_positive {
        0
    } else {
        HSYNC_NEGATIVE
    } | if timing.vertical_sync_positive {
        0
    } else {
        VSYNC_NEGATIVE
    };
    let hertz = timing.clock_khz * 1000;
    let size = pair(timing.width, timing.height);
    let window = window_of(head) * WINDOW_STRIDE;
    let head_at = head * HEAD_STRIDE;
    push.methods(SOR_CONTROL + sor * SOR_STRIDE, &[1 << head | PROTOCOL_DP_A]);
    push.methods(WINDOW_CONTROL + window, &[head, PACKED_4_BYTES]);
    push.methods(WINDOW_USAGE_BOUNDS + window, &[surface.0 | SCALER_TWO_TAPS]);
    push.methods(HEAD_OUTPUT_RESOURCE + head_at, &[polarity | DEPTH_24_444]);
    push.methods(HEAD_PIXEL_CLOCK + head_at, &[hertz]);
    push.methods(HEAD_PIXEL_CLOCK_MAX + head_at, &[hertz]);
    push.methods(HEAD_USAGE_BOUNDS + head_at, &[OUTPUT_SCALER_TWO_TAPS]);
    push.methods(HEAD_VIEWPORT_POINT_IN + head_at, &[0, size]);
    push.methods(HEAD_VIEWPORT_SIZE_OUT + head_at, &[size]);
    push.methods(HEAD_RASTER + head_at, &raster(timing));
    push.methods(CORE_UPDATE, &[0]);
    push
}

/// The core channel's methods showing head `head`'s cursor, its image `offset` bytes into the
/// cursor's context DMA with its hot spot at `hot`, or hiding it with `None`; then the update.
pub fn cursor_methods(head: u32, shown: Option<(u64, (u32, u32))>) -> Push {
    let mut push = Push::default();
    let head_at = head * HEAD_STRIDE;
    match shown {
        Some((offset, (x, y))) => {
            let control = CURSOR_ENABLE
                | CURSOR_FORMAT_A8R8G8B8
                | CURSOR_SIZE_64
                | x.min(CURSOR_SIDE - 1) << CURSOR_HOT_X_SHIFT
                | y.min(CURSOR_SIDE - 1) << CURSOR_HOT_Y_SHIFT;
            push.methods(HEAD_CURSOR_DMA + head_at, &[CURSOR_HANDLE]);
            push.methods(
                HEAD_CURSOR_OFFSET + head_at,
                &[(offset >> SURFACE_UNIT_SHIFT) as u32],
            );
            push.methods(HEAD_CURSOR_CONTROL + head_at, &[control, CURSOR_STRAIGHT_ALPHA]);
        }
        None => push.methods(HEAD_CURSOR_CONTROL + head_at, &[0]),
    }
    push.methods(CORE_UPDATE, &[0]);
    push
}

/// The cursor channel's position word for a hot spot at (`x`, `y`) on the head's raster.
pub fn cursor_point(x: u32, y: u32) -> u32 {
    pair(x & 0xffff, y & 0xffff)
}

/// A window's methods flipping to the surface `offset` bytes into its context DMA, with its
/// notifier `notifier` bytes into the notifiers' context DMA written when the flip is done.
pub fn flip_methods(offset: u64, notifier: u32) -> Push {
    let mut push = Push::default();
    push.methods(WINDOW_NOTIFIER_DMA, &[NOTIFIER_HANDLE]);
    push.methods(
        WINDOW_NOTIFIER_CONTROL,
        &[(notifier >> NOTIFIER_UNIT_SHIFT) << NOTIFIER_UNIT_SHIFT],
    );
    push.methods(WINDOW_OFFSET, &[(offset >> SURFACE_UNIT_SHIFT) as u32]);
    push.methods(WINDOW_UPDATE, &[RELEASE_ELV]);
    push
}

/// Whether a notifier's first word says its flip finished.
pub fn notifier_finished(first_word: u32) -> bool {
    first_word >> NOTIFIER_STATUS_SHIFT == NOTIFIER_FINISHED
}

/// A window's methods showing the pitch surface (width, height, row bytes) at the start of
/// context DMA `handle`, stretched to `out` (the head's raster size), then the window's update.
pub fn window_methods(surface: (u32, u32, u32), out: (u32, u32), handle: u32) -> Push {
    let mut push = Push::default();
    let (width, height, pitch) = surface;
    let size = pair(width, height);
    let out = pair(out.0, out.1);
    push.methods(WINDOW_PRESENT, &[0]);
    push.methods(
        WINDOW_SIZE,
        &[size, 0, FORMAT_X8R8G8B8, pitch >> PITCH_UNIT_SHIFT],
    );
    push.methods(WINDOW_CONTEXT_DMA, &[handle]);
    push.methods(WINDOW_OFFSET, &[0]);
    push.methods(WINDOW_POINT_IN, &[0]);
    push.methods(WINDOW_SIZE_IN, &[size]);
    push.methods(WINDOW_SIZE_OUT, &[out]);
    push.methods(WINDOW_UPDATE, &[RELEASE_ELV]);
    push
}

/// The hash table slot of `handle` for channel `channel`.
pub fn hash_slot(handle: u32, channel: u32) -> u32 {
    let mut hash = 0;
    let mut rest = handle;
    while rest != 0 {
        hash ^= rest & ((1 << HASH_BITS) - 1);
        rest >>= HASH_BITS;
    }
    hash ^ channel << (HASH_BITS - 4)
}

/// A hash table entry's context: channel `channel`, the object at `offset` in the instance
/// memory, client `client`.
pub fn hash_context(channel: u32, offset: u32, client: u32) -> u32 {
    let client = client & CONTEXT_CLIENT_MASK;
    channel << CONTEXT_CHANNEL_SHIFT | offset << CONTEXT_OFFSET_SHIFT | client
}

/// The five words of a context DMA over video memory from byte `start`, `bytes` long, readable
/// and writable, pitch.
pub fn context_dma(start: u64, bytes: u64) -> [u32; 5] {
    let first = start >> 8;
    let last = (start + bytes - 1) >> 8;
    [
        DMA_VIDEO_MEMORY | DMA_READ_WRITE,
        first as u32,
        (first >> 32) as u32,
        last as u32,
        (last >> 32) as u32,
    ]
}

/// The single-stream DisplayPort configuration for `timing` over `lanes` lanes at `link_khz`
/// (the per-lane symbol rate in kHz): its watermark and its horizontal and vertical blank
/// symbols; `None` when the mode does not fit the link.
pub fn stream_symbols(
    timing: &Timing,
    link_khz: u32,
    lanes: u32,
    enhanced: bool,
) -> Option<(u32, u32, u32)> {
    let symbol_rate = u64::from(link_khz) * 1000;
    let pixel_rate = u64::from(timing.clock_khz) * 1000;
    let lanes64 = u64::from(lanes);
    let surface_width = u64::from(timing.width);
    let raster_width = surface_width + u64::from(timing.horizontal_blank);
    if pixel_rate * BITS_PER_PIXEL >= 8 * symbol_rate * lanes64 || surface_width <= 60 {
        return None;
    }
    let ratio = pixel_rate * BITS_PER_PIXEL * PRECISION / (8 * symbol_rate * lanes64);
    let ratio_part = ratio * TRANSFER_UNIT * (PRECISION - ratio) / PRECISION;
    let per_lane = BITS_PER_PIXEL * PRECISION / (8 * lanes64);
    let watermark = (WATERMARK_ADJUST + (2 * per_lane + ratio_part) / PRECISION) as u32;
    let symbols_per_line = (surface_width * BITS_PER_PIXEL / (8 * lanes64)) as u32;
    if watermark > WATERMARK_MOST || watermark > symbols_per_line {
        return None;
    }
    let watermark = watermark.max(WATERMARK_LEAST);
    let framing = if enhanced { 3 * 8 * lanes64 } else { 0 };
    let remainder = surface_width % lanes64;
    let steering = if remainder != 0 {
        (lanes64 - remainder) * BITS_PER_PIXEL
    } else {
        0
    };
    let blanking_bits = 3 * 8 * lanes64 + framing + 3 * 8 * 4 + steering;
    let blanking_clocks = blanking_bits * PRECISION / (8 * lanes64);
    let least_blank = blanking_clocks * pixel_rate / symbol_rate / PRECISION + 12;
    if least_blank > raster_width - surface_width {
        return None;
    }
    let latency = match lanes {
        1 => 9,
        2 => 6,
        _ => 3,
    };
    let horizontal = ((raster_width - surface_width - least_blank) * symbol_rate / pixel_rate)
        as i64
        - 4
        - latency;
    let vertical_latency = match lanes {
        1 => 39,
        2 => 21,
        _ => 12,
    };
    let vertical = match surface_width {
        width if width < 40 => 0,
        width => ((width - 40) * symbol_rate / pixel_rate) as i64 - 1 - vertical_latency,
    };
    Some((watermark, horizontal.max(0) as u32, vertical.max(0) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hd() -> Timing {
        Timing {
            clock_khz: 148_500,
            width: 1920,
            height: 1080,
            horizontal_blank: 280,
            vertical_blank: 45,
            horizontal_sync_offset: 88,
            horizontal_sync_width: 44,
            vertical_sync_offset: 4,
            vertical_sync_width: 5,
            horizontal_sync_positive: true,
            vertical_sync_positive: true,
        }
    }

    #[test]
    fn the_raster_counts_from_the_sync_start() {
        let [size, sync_end, blank_end, blank_start] = raster(&hd());
        assert_eq!(size, pair(2200, 1125));
        assert_eq!(sync_end, pair(43, 4));
        assert_eq!(blank_end, pair(191, 40));
        assert_eq!(blank_start, pair(2111, 1120));
    }

    #[test]
    fn methods_carry_their_counts_and_end_in_an_update() {
        let push = core_methods(0, 2, &hd(), (1920, 1080));
        assert_eq!(push.words[0], 1 << 18 | 0x340);
        assert_eq!(push.words[1], 1 | PROTOCOL_DP_A);
        assert_eq!(&push.words[push.words.len() - 2..], &[1 << 18 | 0x200, 0]);
        let second = core_methods(1, 0, &hd(), (1920, 1080));
        assert_eq!(second.words[1], 2 | PROTOCOL_DP_A);
        assert_eq!(second.words[2], 2 << 18 | (0x1000 + 2 * 0x80));
        assert_eq!(second.words[3], 1);
        let window = window_methods((1920, 1080, 7680), (1920, 1080), SURFACE_HANDLE);
        assert_eq!(window.words[2], 4 << 18 | 0x224);
        assert_eq!(window.words[6], 7680 >> 6);
    }

    #[test]
    fn a_flip_names_its_notifier_and_offset_and_ends_in_an_update() {
        let flip = flip_methods(0x80_0000, 32);
        assert_eq!(flip.words[1], NOTIFIER_HANDLE);
        assert_eq!(flip.words[3], 32);
        assert_eq!(flip.words[4], 1 << 18 | 0x260);
        assert_eq!(flip.words[5], 0x8000);
        assert_eq!(&flip.words[6..], &[1 << 18 | 0x200, RELEASE_ELV]);
        assert!(notifier_finished(2 << 30));
        assert!(!notifier_finished(1 << 30));
    }

    #[test]
    fn the_cursor_takes_its_image_hot_spot_and_blending_on_its_head() {
        let shown = cursor_methods(1, Some((0x1_0000, (3, 70))));
        assert_eq!(shown.words[0], 1 << 18 | (0x2088 + 0x400));
        assert_eq!(shown.words[3], 0x100);
        let control = shown.words[5];
        assert_eq!(control & 0xff, 0xcf);
        assert_eq!(control >> 12 & 0xff, 3);
        assert_eq!(control >> 20 & 0xff, 63);
        assert_eq!(shown.words[6], CURSOR_STRAIGHT_ALPHA);
        let hidden = cursor_methods(0, None);
        assert_eq!(&hidden.words[..2], &[1 << 18 | 0x209c, 0]);
        assert_eq!(cursor_area(0), 0x69_0000 + 72 * 0x1000);
        assert_eq!(window_put(2), 0x69_2000);
        assert_eq!(cursor_point(10, 20), 20 << 16 | 10);
    }

    #[test]
    fn hash_entries_name_the_channel_offset_and_client() {
        assert_eq!(hash_slot(0x0000_0401, 1), 0x40);
        assert_eq!(hash_context(1, 0x2000, 0xc1d0_0000), 1 << 25 | 0x2000 << 9);
        assert_eq!(context_dma(0x100, 0x200), [0x5, 0x1, 0, 0x2, 0]);
    }

    #[test]
    fn full_hd_fits_four_hbr_lanes_with_the_least_watermark() {
        let (watermark, horizontal, vertical) = stream_symbols(&hd(), 270_000, 4, true).unwrap();
        assert!((WATERMARK_LEAST..=WATERMARK_MOST).contains(&watermark));
        assert!(horizontal > 0 && vertical > 0);
        assert_eq!(stream_symbols(&hd(), 162_000, 1, true), None);
    }
}
