//! Compressed pictures over HDMI 2.1 (#237): when a sink's Fixed Rate Link is too slow for a
//! format, its HDMI Forum block says how it takes the picture through DSC 1.2: on which link, in
//! how many slices a line at which pixel rate each, and how many bytes of compressed line it
//! buffers. From those come the slices (as few as reach the pixel rate), their height (the least
//! from 96 lines up that divides the picture's), and the most bits a pixel that both the buffer
//! and the link carry.

use super::dsc::{self, Dsc, DscPanel};
use super::hdmi_sink::{FrlLink, HdmiSink};
use crate::edid::Timing;

const BITS_PER_COMPONENT: u32 = 8;
const MOST_BITS_PER_PIXEL: u32 = 12;
const LEAST_BITS_PER_PIXEL: u32 = 9;
const LEAST_SLICE_LINES: u32 = 96;
const WIDEST_SLICE: u32 = 2048;
const SLOW_SLICE_KHZ: u32 = 340_000;
const FAST_SLICE_KHZ: u32 = 400_000;
const SLOW_SLICES_UP_TO_KHZ: u32 = 2_720_000;
const BYTES_PER_KILOBYTE: u32 = 1024;

/// A picture as it goes over a Fixed Rate Link compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressedPicture {
    pub dsc: Dsc,
    /// The link training starts at.
    pub link: FrlLink,
}

impl CompressedPicture {
    /// The compressed bytes in a line of the picture.
    pub fn line_bytes(&self) -> u32 {
        self.dsc.chunk_bytes * self.dsc.panel.slice_count
    }
}

fn sink_slices(code: u8) -> Option<(u32, u32)> {
    match code {
        1 => Some((1, SLOW_SLICE_KHZ)),
        2 => Some((2, SLOW_SLICE_KHZ)),
        3 => Some((4, SLOW_SLICE_KHZ)),
        4 => Some((8, SLOW_SLICE_KHZ)),
        5 => Some((8, FAST_SLICE_KHZ)),
        6 => Some((12, FAST_SLICE_KHZ)),
        7 => Some((16, FAST_SLICE_KHZ)),
        _ => None,
    }
}

fn slices_for(sink: &HdmiSink, timing: &Timing, encoder_slices: &[u32]) -> Option<u32> {
    let (most, sink_khz) = sink_slices(sink.dsc_max_slices)?;
    let slice_khz = match timing.clock_khz <= SLOW_SLICES_UP_TO_KHZ {
        true => SLOW_SLICE_KHZ,
        false => sink_khz,
    };
    encoder_slices.iter().copied().find(|&slices| {
        slices <= most
            && timing.width.is_multiple_of(slices)
            && timing.width / slices <= WIDEST_SLICE
            && timing.clock_khz.div_ceil(slices) <= slice_khz.min(sink_khz)
    })
}

fn slice_lines(height: u32) -> Option<u32> {
    (LEAST_SLICE_LINES..=height)
        .step_by(2)
        .find(|lines| height.is_multiple_of(*lines))
}

/// How the picture `timing` goes to `sink` compressed by an encoder that makes one of
/// `encoder_slices` slices a line (fewest first); `None` when the sink takes no DSC 1.2 or its
/// limits do not reach the format.
pub fn compressed_picture(
    sink: &HdmiSink,
    timing: &Timing,
    encoder_slices: &[u32],
) -> Option<CompressedPicture> {
    if !sink.dsc_1p2 {
        return None;
    }
    let link = FrlLink::of_code(sink.dsc_max_frl)?;
    let slice_count = slices_for(sink, timing, encoder_slices)?;
    let slice_height = slice_lines(timing.height)?;
    let buffer_bytes = (u32::from(sink.dsc_chunk_kilobytes) + 1) * BYTES_PER_KILOBYTE;
    (LEAST_BITS_PER_PIXEL..=MOST_BITS_PER_PIXEL)
        .rev()
        .filter(|&bits_per_pixel| link.carries(timing.clock_khz, bits_per_pixel))
        .find_map(|bits_per_pixel| {
            let panel = DscPanel {
                slice_width: timing.width / slice_count,
                slice_height,
                slice_count,
                bits_per_component: BITS_PER_COMPONENT,
                bits_per_pixel,
                version_minor: 2,
                block_prediction: true,
                compression_mode_command: false,
            };
            let dsc = dsc::configure_for_hdmi(&panel, timing.width, timing.height)?;
            let picture = CompressedPicture { dsc, link };
            (picture.line_bytes() <= buffer_bytes).then_some(picture)
        })
}

#[cfg(test)]
mod tests {
    use super::super::hdmi_sink::vic_timing;
    use super::*;

    const ENCODER: [u32; 2] = [4, 8];

    fn sink(link: u8, slices: u8, kilobytes: u8) -> HdmiSink {
        HdmiSink {
            dsc_1p2: true,
            dsc_max_frl: link,
            dsc_max_slices: slices,
            dsc_chunk_kilobytes: kilobytes,
            ..HdmiSink::default()
        }
    }

    #[test]
    fn an_8k60_picture_takes_eight_slices_at_the_most_bits_the_link_carries() {
        let timing = vic_timing(199).unwrap();
        let picture = compressed_picture(&sink(5, 7, 11), &timing, &ENCODER).unwrap();
        let panel = picture.dsc.panel;
        assert_eq!((panel.slice_count, panel.slice_width), (8, 960));
        assert_eq!((panel.slice_height, panel.bits_per_pixel), (96, 12));
        assert_eq!(picture.line_bytes(), 11_520);
        let buffered = compressed_picture(&sink(5, 7, 9), &timing, &ENCODER).unwrap();
        assert_eq!(buffered.dsc.panel.bits_per_pixel, 10);
        assert_eq!(compressed_picture(&sink(3, 7, 11), &timing, &ENCODER), None);
        assert_eq!(compressed_picture(&sink(5, 3, 11), &timing, &ENCODER), None);
        assert_eq!(
            compressed_picture(&HdmiSink::default(), &timing, &ENCODER),
            None
        );
    }

    #[test]
    fn a_4k120_picture_takes_four_slices_on_a_24_gigabit_link() {
        let timing = vic_timing(118).unwrap();
        let picture = compressed_picture(&sink(3, 3, 7), &timing, &ENCODER).unwrap();
        let panel = picture.dsc.panel;
        assert_eq!((panel.slice_count, panel.slice_height), (4, 108));
        assert_eq!(panel.bits_per_pixel, 12);
        assert_eq!(picture.link.rate(), 24);
    }
}
