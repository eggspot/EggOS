//! What a further pipe of Intel's display engine needs before it can show a picture (#236): its
//! power wells, and a share of the display's data buffer with watermarks that fit it. Each pipe
//! has a fixed share, so lighting one never moves another's; the first screen's pipe is cut to
//! its share once, when the driver takes the display, before anything else is lit.

use crate::edid::Timing;
use crate::io::RegisterIo;

const PIPE_STRIDE: usize = 0x1000;
const POWER_WELLS: usize = 0x4_5404;
const BUFFER_SLICES: [usize; 4] = [0x4_5008, 0x4_4fe8, 0x4_4300, 0x4_4304];
const SLICE_REQUEST: u32 = 1 << 31;
const SLICE_POWERED: u32 = 1 << 30;
const MBUS_CONTROL: usize = 0x4_438c;
const MBUS_JOINED: u32 = 1 << 31;
const MBUS_JOINS_NO_PIPE: u32 = 7 << 26;
const PIPE_MBUS_CREDITS: usize = 0x7_003c;
const PLANE_WATERMARKS: usize = 0x7_0240;
const PLANE_TRANSITION_WATERMARK: usize = 0x7_0268;
const PLANE_BUFFER: usize = 0x7_027c;
const CURSOR_WATERMARKS: usize = 0x7_0140;
const CURSOR_TRANSITION_WATERMARK: usize = 0x7_0168;
const CURSOR_BUFFER: usize = 0x7_017c;
const WATERMARK_LEVELS: usize = 8;
const WATERMARK_ENABLE: u32 = 1 << 31;
const WATERMARK_LINES_SHIFT: u32 = 14;
const WATERMARK_BLOCKS: u32 = 0xfff;
const MOST_WATERMARK_LINES: u32 = 31;
const CURSOR_BLOCKS: u32 = 32;
const CURSOR_WATERMARK_BLOCKS: u32 = 16;
const BLOCK_BYTES: u64 = 512;
const BYTES_PER_PIXEL: u64 = 4;
const MEMORY_LATENCY_US: u64 = 40;

/// The pipes that can be given a share: A, B and C.
pub const PIPES: usize = 3;

/// How the engine arranges its power wells and its data buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Display 9: one slice of the buffer, one power well for pipes B and C.
    Skylake,
    /// Displays 11 and 12: two slices, a power well a pipe, each needing the one before it.
    Ice,
    /// Displays 13 and 14: four slices in two groups, a power well of its own for each pipe.
    Alder,
}

impl Layout {
    fn wells(self, pipe: usize) -> &'static [u32] {
        match (self, pipe) {
            (Self::Skylake, 0) | (Self::Ice, 0) => &[],
            (Self::Skylake, _) => &[15],
            (Self::Ice, 1) => &[1, 2],
            (Self::Ice, _) => &[1, 2, 3],
            (Self::Alder, 0) => &[5],
            (Self::Alder, 1) => &[1, 6],
            (Self::Alder, _) => &[1, 7],
        }
    }

    fn slices(self, pipe: usize) -> &'static [usize] {
        match (self, pipe) {
            (Self::Skylake, _) | (Self::Ice, 0) => &[0],
            (Self::Ice, _) => &[1],
            (Self::Alder, 0) => &[0, 1],
            (Self::Alder, _) => &[2, 3],
        }
    }

    fn share(self, pipe: usize) -> (u32, u32) {
        match (self, pipe) {
            (Self::Skylake, pipe) => (297 * pipe as u32, 297 * (pipe as u32 + 1)),
            (Self::Ice, 0) => (0, 1024),
            (Self::Ice, 1) => (1024, 1536),
            (Self::Ice, _) => (1536, 2048),
            (Self::Alder, 0) => (0, 2048),
            (Self::Alder, 1) => (0, 1024),
            (Self::Alder, _) => (1024, 2048),
        }
    }

    fn plane_blocks(self, pipe: usize) -> u32 {
        let (start, end) = self.share(pipe);
        end - start - CURSOR_BLOCKS
    }
}

fn wait_for<R: RegisterIo + ?Sized>(
    regs: &R,
    place: usize,
    bit: u32,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    while regs.read32(place) & bit == 0 {
        if !keep_waiting() {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Turns on the power wells pipe `pipe` is in, in order; whether its own came on.
pub fn power_up<R: RegisterIo + ?Sized>(
    regs: &R,
    layout: Layout,
    pipe: usize,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    let mut on = true;
    for well in layout.wells(pipe) {
        let (state, request) = (1 << (2 * well), 1 << (2 * well + 1));
        regs.write32(POWER_WELLS, regs.read32(POWER_WELLS) | request);
        let own = layout.wells(pipe).last() == Some(well);
        on = match own {
            true => wait_for(regs, POWER_WELLS, state, keep_waiting),
            false => {
                let mut polls = 1_000;
                wait_for(regs, POWER_WELLS, state, &mut || {
                    polls -= 1;
                    polls > 0
                })
            }
        };
    }
    on
}

fn power_slices<R: RegisterIo + ?Sized>(
    regs: &R,
    layout: Layout,
    pipe: usize,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    layout.slices(pipe).iter().all(|&slice| {
        let place = BUFFER_SLICES[slice];
        regs.write32(place, regs.read32(place) | SLICE_REQUEST);
        wait_for(regs, place, SLICE_POWERED, keep_waiting)
    })
}

fn write_share<R: RegisterIo + ?Sized>(regs: &R, layout: Layout, pipe: usize) {
    let (start, end) = layout.share(pipe);
    let at = pipe * PIPE_STRIDE;
    let range = |start: u32, end: u32| (end - 1) << 16 | start;
    regs.write32(PLANE_BUFFER + at, range(start, end - CURSOR_BLOCKS));
    regs.write32(CURSOR_BUFFER + at, range(end - CURSOR_BLOCKS, end));
    regs.write32(
        CURSOR_WATERMARKS + at,
        WATERMARK_ENABLE | 1 << WATERMARK_LINES_SHIFT | CURSOR_WATERMARK_BLOCKS,
    );
    for level in 1..WATERMARK_LEVELS {
        regs.write32(CURSOR_WATERMARKS + at + 4 * level, 0);
    }
    regs.write32(CURSOR_TRANSITION_WATERMARK + at, 0);
}

/// Cuts pipe `pipe`, which the firmware lit, to its share of the buffer: its watermarks that no
/// longer fit are lowered (the first) or turned off (the deeper sleep ones). The plane takes it
/// with its next surface, the cursor with its next position.
pub fn keep_to_share<R: RegisterIo + ?Sized>(regs: &R, layout: Layout, pipe: usize) {
    let blocks = layout.plane_blocks(pipe);
    let at = PLANE_WATERMARKS + pipe * PIPE_STRIDE;
    for level in 0..WATERMARK_LEVELS {
        let place = at + 4 * level;
        let watermark = regs.read32(place);
        if watermark & WATERMARK_ENABLE == 0 || watermark & WATERMARK_BLOCKS < blocks {
            continue;
        }
        let lowered = match level {
            0 => watermark & !WATERMARK_BLOCKS | blocks / 2,
            _ => 0,
        };
        regs.write32(place, lowered);
    }
    regs.write32(PLANE_TRANSITION_WATERMARK + pipe * PIPE_STRIDE, 0);
    write_share(regs, layout, pipe);
    if layout == Layout::Alder && regs.read32(MBUS_CONTROL) & MBUS_JOINED != 0 {
        regs.write32(MBUS_CONTROL, MBUS_JOINS_NO_PIPE);
    }
}

fn first_watermark(timing: &Timing, blocks: u32) -> u32 {
    let per_line = (u64::from(timing.width) * BYTES_PER_PIXEL).max(1);
    let drained = u64::from(timing.clock_khz) * BYTES_PER_PIXEL * MEMORY_LATENCY_US / 1000;
    let wanted = drained.div_ceil(BLOCK_BYTES) as u32 + 2;
    let kept = wanted.min(blocks * 3 / 4);
    let lines = (u64::from(kept) * BLOCK_BYTES).div_ceil(per_line) as u32;
    WATERMARK_ENABLE | lines.clamp(1, MOST_WATERMARK_LINES) << WATERMARK_LINES_SHIFT | kept
}

/// Gives pipe `pipe` its share of the buffer for a picture at `timing`, with one watermark deep
/// enough for memory's slowest answer; whether the buffer's slices came on. `lit` is the first
/// screen's pipe, whose bus credits it takes.
pub fn give_share<R: RegisterIo + ?Sized>(
    regs: &R,
    layout: Layout,
    (lit, pipe): (usize, usize),
    timing: &Timing,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    if !power_slices(regs, layout, pipe, keep_waiting) {
        return false;
    }
    let at = pipe * PIPE_STRIDE;
    regs.write32(
        PLANE_WATERMARKS + at,
        first_watermark(timing, layout.plane_blocks(pipe)),
    );
    for level in 1..WATERMARK_LEVELS {
        regs.write32(PLANE_WATERMARKS + at + 4 * level, 0);
    }
    regs.write32(PLANE_TRANSITION_WATERMARK + at, 0);
    write_share(regs, layout, pipe);
    if layout == Layout::Alder {
        let credits = regs.read32(PIPE_MBUS_CREDITS + lit * PIPE_STRIDE);
        regs.write32(PIPE_MBUS_CREDITS + at, credits);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::late_output::FULL_HD_60;
    use crate::io::fake::FakeRegs;

    #[test]
    fn shares_of_one_slice_group_never_overlap() {
        for layout in [Layout::Skylake, Layout::Ice, Layout::Alder] {
            for first in 0..PIPES {
                for second in first + 1..PIPES {
                    let (a, b) = (layout.share(first), layout.share(second));
                    let same_group = layout != Layout::Alder || first != 0;
                    assert!(!same_group || a.1 <= b.0 || b.1 <= a.0);
                }
            }
        }
    }

    #[test]
    fn a_watermark_covers_the_latency_and_stays_below_the_share() {
        let full_hd = first_watermark(&FULL_HD_60, 480);
        assert_eq!(full_hd & WATERMARK_BLOCKS, 49);
        assert_eq!(full_hd >> WATERMARK_LINES_SHIFT & 0x1f, 4);
        let tight = first_watermark(&FULL_HD_60, 32);
        assert_eq!(tight & WATERMARK_BLOCKS, 24);
    }

    #[test]
    fn a_pipe_s_own_power_well_decides() {
        let regs = FakeRegs::default();
        assert!(!power_up(&regs, Layout::Ice, 1, &mut || false));
        assert!(power_up(&regs, Layout::Ice, 0, &mut || false));
    }
}
