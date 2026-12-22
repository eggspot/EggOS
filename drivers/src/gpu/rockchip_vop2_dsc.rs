//! The RK3588 VOP2's 8K display stream compressor (#237), which feeds the first HDMI output: it
//! takes video port `port`'s picture four pixels a clock, compresses it in four or eight slices a
//! line, and hands the transmitter 96 bits a clock at an eighth of the pixel clock. Its scan
//! timing follows the port's, its start delayed by as many lines as the rate buffer fills. The
//! picture parameter set goes into its core's registers as sent to the sink, save the rate
//! control ranges, whose fields the core orders from the lowest bit up.

use super::dsc::{Dsc, PPS_BYTES, RANGES};
use crate::edid::Timing;
use crate::io::RegisterIo;

/// The slices a line the compressor makes, fewest first, for a picture above 600 MHz.
pub const SLICES: [u32; 2] = [4, 8];

const SYSTEM_CONTROL: usize = 0x200;
const PIXELS_FROM_REGISTERS: u32 = 1 << 2;
const INTERFACE_HDMI: u32 = 1 << 4;
const FOUR_PIXELS_A_CLOCK: u32 = 2 << 6;
const SLICE_CLOCK_HALVED: u32 = 1 << 8;
const STREAM_CLOCK_HALVED: u32 = 1 << 12;
const SCAN_ENABLED: u32 = 1 << 17;
const RESET: usize = 0x204;
const RESET_RELEASED: u32 = 1 << 0;
const CONFIGURATION_DONE: usize = 0x208;
const START_DELAY: usize = 0x20c;
const TIMING_AT_ONCE: u32 = 1 << 16;
const HTOTAL_HSYNC_END: usize = 0x210;
const HACTIVE_START_END: usize = 0x214;
const VTOTAL_VSYNC_END: usize = 0x218;
const VACTIVE_START_END: usize = 0x21c;
const STATUS: usize = 0x220;
const PARAMETER_SET: usize = 0x4000;
const PARAMETER_BYTES: usize = 88;
const RANGES_AT: usize = 58;
const CORE_CONTROL: usize = 0x40a0;
const CORE_ENABLED: u32 = 1 << 0;
const CORE_STREAM_FORMAT: u32 = 1 << 2 | 1 << 4 | 1 << 5 | 1 << 7 | 1 << 28;
const SLICES_SHIFT: u32 = 16;
const VERSION_1_2: u32 = 1 << 29;
const PARAMETERS_UPDATED: u32 = 1 << 31;
const RESET_SETTLE_READS: u32 = 128;
const STREAM_CLOCK_DIVIDER: u32 = 8;
const BITS_PER_TRANSFER: u32 = 24;
const DELAY_ONE: u32 = 16;
const DELAY_LINES_BEFORE_BITS: u32 = 4 * DELAY_ONE;

fn core_parameters(dsc: &Dsc) -> [u8; PPS_BYTES] {
    let mut bytes = dsc.pps();
    for (index, range) in dsc.ranges.iter().enumerate().take(RANGES) {
        let value = u16::from(range.min_qp)
            | u16::from(range.max_qp) << 5
            | u16::from(range.bpg_offset as u8 & 0x3f) << 10;
        let at = RANGES_AT + index * 2;
        bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn start_delay(timing: &Timing, dsc: &Dsc) -> u32 {
    let stream_clocks = (timing.width + timing.horizontal_blank) / STREAM_CLOCK_DIVIDER;
    let sixteenths = DELAY_LINES_BEFORE_BITS - dsc.bits_per_pixel_x16 / 8;
    stream_clocks * sixteenths / DELAY_ONE
}

/// Sets the powered compressor in `regs` up for the picture `timing` that video port `port`
/// scans out, compressed as `dsc` says; [`start`] sets it going once the port runs.
pub fn configure(regs: &impl RegisterIo, port: usize, timing: &Timing, dsc: &Dsc) {
    let slices = dsc.panel.slice_count;
    let slice_clock = match slices > SLICES[0] {
        true => SLICE_CLOCK_HALVED,
        false => 0,
    };
    let system = port as u32
        | PIXELS_FROM_REGISTERS
        | INTERFACE_HDMI
        | FOUR_PIXELS_A_CLOCK
        | slice_clock
        | STREAM_CLOCK_HALVED
        | SCAN_ENABLED;
    regs.write32(SYSTEM_CONTROL, system);
    regs.write32(
        START_DELAY,
        TIMING_AT_ONCE | start_delay(timing, dsc) & 0xffff,
    );
    let h_start = (timing.horizontal_blank - timing.horizontal_sync_offset) / 2;
    let h_end = h_start + timing.width * dsc.panel.bits_per_pixel / BITS_PER_TRANSFER;
    let h_total = (timing.width + timing.horizontal_blank) / 2;
    let v_start = timing.vertical_blank - timing.vertical_sync_offset;
    regs.write32(
        HTOTAL_HSYNC_END,
        h_total << 16 | timing.horizontal_sync_width / 2,
    );
    regs.write32(HACTIVE_START_END, h_end << 16 | h_start);
    regs.write32(
        VTOTAL_VSYNC_END,
        (timing.height + timing.vertical_blank) << 16 | timing.vertical_sync_width,
    );
    regs.write32(VACTIVE_START_END, (v_start + timing.height) << 16 | v_start);
    regs.write32(RESET, RESET_RELEASED);
    for _ in 0..RESET_SETTLE_READS {
        regs.read32(STATUS);
    }
    regs.write32(CORE_CONTROL, CORE_ENABLED);
    let parameters = core_parameters(dsc);
    for (index, word) in parameters[..PARAMETER_BYTES].chunks_exact(4).enumerate() {
        let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        regs.write32(PARAMETER_SET + index * 4, word);
    }
    regs.write32(
        CORE_CONTROL,
        CORE_ENABLED
            | CORE_STREAM_FORMAT
            | slices.ilog2() << SLICES_SHIFT
            | VERSION_1_2
            | PARAMETERS_UPDATED,
    );
}

/// Sets the configured compressor going, its port out of standby.
pub fn start(regs: &impl RegisterIo) {
    regs.write32(CONFIGURATION_DONE, 1);
}

/// Turns the powered compressor off and holds it in reset.
pub fn stop(regs: &impl RegisterIo) {
    regs.write32(CORE_CONTROL, 0);
    regs.write32(SYSTEM_CONTROL, 0);
    regs.write32(CONFIGURATION_DONE, 1);
    regs.write32(RESET, 0);
}

#[cfg(test)]
mod tests {
    use super::super::hdmi_dsc::compressed_picture;
    use super::super::hdmi_sink::{HdmiSink, vic_timing};
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn an_8k60_picture_is_compressed_in_eight_slices_behind_its_port() {
        let timing = vic_timing(199).unwrap();
        let sink = HdmiSink {
            dsc_1p2: true,
            dsc_max_frl: 5,
            dsc_max_slices: 7,
            dsc_chunk_kilobytes: 11,
            ..HdmiSink::default()
        };
        let dsc = compressed_picture(&sink, &timing, &SLICES).unwrap().dsc;
        let regs = FakeRegs::default();
        configure(&regs, 0, &timing, &dsc);
        start(&regs);
        let writes = regs.writes();
        assert!(writes.contains(&(SYSTEM_CONTROL, 0x2_1194)));
        assert!(writes.contains(&(HTOTAL_HSYNC_END, 4500 << 16 | 88)));
        assert!(writes.contains(&(HACTIVE_START_END, (384 + 3840) << 16 | 384)));
        assert!(writes.contains(&(START_DELAY, 1 << 16 | 2812)));
        assert!(writes.contains(&(PARAMETER_SET, 0x8b00_0012)));
        let ranges = u32::from(dsc.ranges[1].min_qp)
            | u32::from(dsc.ranges[1].max_qp) << 5
            | u32::from(dsc.ranges[1].bpg_offset as u8 & 0x3f) << 10;
        let shared = writes
            .iter()
            .find(|&&(at, _)| at == PARAMETER_SET + 60)
            .unwrap();
        assert_eq!(shared.1 & 0xffff, ranges);
        assert_eq!(writes.last(), Some(&(CONFIGURATION_DONE, 1)));
    }
}
