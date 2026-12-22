//! HDMI and DVI streams of AMD's DCN 3.x (#236): after the video BIOS set a stream encoder up
//! for TMDS, its HDMI packet engine (8 bits a colour, scrambled with the clock lane at a quarter
//! of the rate above 340 MHz), the general control packet and the AVI InfoFrame, which goes out
//! as generic packet 0 of the encoder's packet generator on every frame.

use super::amd_dcn::{DIG_FRONT_END_CONTROL, DisplayEngine, Generation, STREAM_STRIDE};
use super::amd_pipe::Signal;
use super::hdmi_sink::{avi_infoframe, needs_scrambling, vic_of};
use crate::edid::Timing;
use crate::io::RegisterIo;

pub(super) const HDMI_CONTROL: u32 = 0x2093;
pub(super) const HDMI_BLANK_PACKETS: u32 = 0x2097;
pub(super) const HDMI_GENERIC_PACKETS: u32 = 0x209a;
pub(super) const HDMI_GENERAL_CONTROL: u32 = 0x209d;
pub(super) const HDMI_GENERIC_LINES: u32 = 0x209e;
pub(super) const HDMI_DOUBLE_BUFFER: u32 = 0x20a6;
const PACKET_INDEX: u32 = 0x2068;
const PACKET_DATA: u32 = 0x2069;
const PACKET_UPDATE_NOW: u32 = 0x206b;
const PACKET_STATUS: u32 = 0x206c;
const PHY_CLOCK_RESYNC: [u32; 6] = [0x40, 0x41, 0x42, 0x43, 0x4c, 0x7e];

const KEEPOUT: u32 = 1;
const SCRAMBLE: u32 = 1 << 1;
const QUARTER_CLOCK_LANE: u32 = 1 << 2;
const NO_EXTRA_NULL_PACKET: u32 = 1 << 3;
const PACKET_VERSION_1: u32 = 1 << 4;
const DEEP_COLOUR: u32 = 1 << 24 | 0x3 << 28;
const PIXEL_FORMAT_35: u32 = 0x7 << 12;
const PIXEL_FORMAT: u32 = 1 << 28 | 0x3 << 30;
const NULL_PACKETS: u32 = 1;
const GENERAL_CONTROL_EACH_FRAME: u32 = 0x3 << 4;
const CONTENT_PROTECTION_PACKETS: u32 = 1 << 12;
const MUTED: u32 = 1;
const DOUBLE_BUFFER_OFF: u32 = 1 << 12;
const GENERIC_0_EACH_FRAME: u32 = 0x3;
const GENERIC_0_LINE_MASK: u32 = 0xffff;
const GENERIC_0_LINE: u32 = 2;
const PACKET_CONFLICT: u32 = 1 << 1;
const PACKET_CONFLICT_CLEAR: u32 = 1 << 4;
const PACKET_WORDS: usize = 9;
const CONFLICT_POLLS: u32 = 10_000;
const PHY_DEEP_COLOUR: u32 = 0x3 << 4;
const PHY_DOUBLE_RATE: u32 = 1 << 9;

fn packet_words(frame: &[u8]) -> [u32; PACKET_WORDS] {
    let mut bytes = [0u8; PACKET_WORDS * 4];
    let (header, body) = frame.split_at(frame.len().min(3));
    bytes[..header.len()].copy_from_slice(header);
    bytes[4..4 + body.len()].copy_from_slice(body);
    let mut words = [0u32; PACKET_WORDS];
    for (word, field) in words.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *word = u32::from_le_bytes(*field);
    }
    words
}

impl<R: RegisterIo> DisplayEngine<R> {
    fn update_stream(&self, place: u32, stream: usize, clear: u32, set: u32) {
        let value = self.read_at(place, STREAM_STRIDE, stream);
        self.write_at(place, STREAM_STRIDE, stream, value & !clear | set);
    }

    /// Has the clock of PHY `phy` leave its PLL at one pixel a character.
    pub(super) fn pass_phy_clock(&self, phy: usize) {
        let Some(&place) = PHY_CLOCK_RESYNC.get(phy) else {
            return;
        };
        let doubled = match self.generation {
            Generation::Dcn2 | Generation::Dcn30 => PHY_DOUBLE_RATE,
            _ => 0,
        };
        let at = self.clock_offset(place, 0);
        let kept = self.regs.read32(at) & !(PHY_DEEP_COLOUR | doubled);
        self.regs.write32(at, kept);
    }

    /// Sets the TMDS stream `stream`, already set up by the video BIOS, for `timing` as `signal`.
    pub(super) fn send_tmds(&self, stream: usize, signal: Signal, timing: &Timing) {
        let format = match self.generation {
            Generation::Dcn35 => PIXEL_FORMAT_35,
            _ => {
                self.update_stream(DIG_FRONT_END_CONTROL, stream, PIXEL_FORMAT, 0);
                0
            }
        };
        if signal != Signal::Hdmi {
            self.update_stream(HDMI_CONTROL, stream, format, 0);
            self.update_stream(HDMI_GENERIC_PACKETS, stream, GENERIC_0_EACH_FRAME, 0);
            return;
        }
        let fast = match needs_scrambling(timing.clock_khz) {
            true => SCRAMBLE | QUARTER_CLOCK_LANE,
            false => 0,
        };
        self.update_stream(
            HDMI_CONTROL,
            stream,
            format | DEEP_COLOUR | SCRAMBLE | QUARTER_CLOCK_LANE,
            KEEPOUT | NO_EXTRA_NULL_PACKET | PACKET_VERSION_1 | fast,
        );
        self.update_stream(
            HDMI_BLANK_PACKETS,
            stream,
            CONTENT_PROTECTION_PACKETS,
            NULL_PACKETS | GENERAL_CONTROL_EACH_FRAME,
        );
        self.update_stream(HDMI_GENERAL_CONTROL, stream, MUTED, 0);
        self.update_stream(HDMI_DOUBLE_BUFFER, stream, 0, DOUBLE_BUFFER_OFF);
    }

    /// Has the HDMI stream `stream`, once its PHY runs, tell the sink what `timing` is.
    pub(super) fn describe_picture(&self, stream: usize, timing: &Timing) {
        let mut polls = CONFLICT_POLLS;
        let status = (PACKET_STATUS, STREAM_STRIDE, stream);
        let _ = self.wait_for(status, PACKET_CONFLICT, false, &mut || {
            polls -= 1;
            polls > 0
        });
        self.update_stream(PACKET_STATUS, stream, 0, PACKET_CONFLICT_CLEAR);
        self.write_at(PACKET_INDEX, STREAM_STRIDE, stream, 0);
        for word in packet_words(&avi_infoframe(vic_of(timing))) {
            self.write_at(PACKET_DATA, STREAM_STRIDE, stream, word);
        }
        self.update_stream(PACKET_UPDATE_NOW, stream, 0, 1);
        self.update_stream(
            HDMI_GENERIC_LINES,
            stream,
            GENERIC_0_LINE_MASK,
            GENERIC_0_LINE,
        );
        self.update_stream(HDMI_GENERIC_PACKETS, stream, 0, GENERIC_0_EACH_FRAME);
    }
}

#[cfg(test)]
mod tests {
    use super::super::amd_pipe::Segments;
    use super::super::hdmi_sink::FULL_HD_60;
    use super::*;
    use crate::io::fake::FakeRegs;

    const PIPES: u32 = 0x34c0;

    fn sent(version: (u8, u8, u8), signal: Signal, timing: &Timing) -> Vec<(usize, u32)> {
        let regs = FakeRegs::default();
        let segments = Segments {
            clocks: 0xc0,
            pipes: PIPES,
            blender: 0x9000,
        };
        let engine = DisplayEngine::unlit(&regs, version, segments).unwrap();
        engine.send_tmds(1, signal, timing);
        if signal == Signal::Hdmi {
            engine.describe_picture(1, timing);
        }
        regs.writes()
    }

    fn uhd_60() -> Timing {
        super::super::hdmi_sink::vic_timing(97).unwrap()
    }

    fn at(place: u32) -> usize {
        (PIPES + place) as usize * 4
    }

    #[test]
    fn a_packet_s_checksum_starts_its_second_word() {
        let words = packet_words(&avi_infoframe(16));
        assert_eq!(words[0], 0x000d_0282);
        assert_eq!(words[2] & 0xff, 16);
        assert_eq!(words[5..], [0; 4]);
    }

    #[test]
    fn a_4k60_stream_is_scrambled_and_full_hd_is_not() {
        let fast = sent((3, 0, 0), Signal::Hdmi, &uhd_60());
        assert!(fast.contains(&(at(0x2193), 0x1f)));
        let slow = sent((3, 0, 0), Signal::Hdmi, &FULL_HD_60);
        assert!(slow.contains(&(at(0x2193), 0x19)));
        assert!(slow.contains(&(at(0x219a), 3)));
    }

    #[test]
    fn the_packet_engine_moves_with_the_version() {
        let later = sent((3, 2, 0), Signal::Hdmi, &FULL_HD_60);
        assert!(later.contains(&(at(0x2194), 0x19)));
        let newest = sent((3, 5, 0), Signal::Hdmi, &FULL_HD_60);
        assert!(newest.contains(&(at(0x21c2), 0x19)));
        assert!(newest.contains(&(at(0x218c), 0)));
    }

    #[test]
    fn a_dvi_stream_carries_no_packets() {
        let sent = sent((3, 0, 0), Signal::Dvi, &FULL_HD_60);
        assert!(!sent.iter().any(|&(_, value)| value != 0));
    }
}
