//! What an HDMI sink takes, from its EDID's CEA extension, the AVI and audio InfoFrames a source
//! sends it, and the SCDC registers that switch an HDMI 2.0 sink's descrambler on (#228, #229):
//! shared by every HDMI transmitter. Above a 340 MHz TMDS character rate the sink must offer
//! SCDC (its HDMI Forum vendor block says so) and gets scrambling and the 1/40 TMDS bit clock
//! ratio in its `TMDS_Config` register, at DDC address 0x54; its `Scrambler_Status` register
//! shows when it locked.
//!
//! An HDMI 2.1 sink also says in its HDMI Forum block (or the HF-SCDB) the fastest Fixed Rate
//! Link it trains to and its DSC 1.2 limits, and its video format preference block may name a
//! CTA format, such as 3840 by 2160 at 120 Hz, as its preferred one ahead of any detailed
//! timing (#233). An FRL link carries 16 bits of picture in every 18 it sends.

pub use super::late_output::FULL_HD_60;

/// HD at 60 Hz (CTA-861's format 4), for a source too slow for Full HD.
pub const HD_60: crate::edid::Timing = crate::edid::Timing {
    clock_khz: 74_250,
    width: 1280,
    height: 720,
    horizontal_blank: 370,
    vertical_blank: 30,
    horizontal_sync_offset: 110,
    horizontal_sync_width: 40,
    vertical_sync_offset: 5,
    vertical_sync_width: 5,
    horizontal_sync_positive: true,
    vertical_sync_positive: true,
};

const SCDC_TMDS_CONFIG: u8 = 0x20;
const SCDC_SCRAMBLING: u8 = 1 << 0;
const SCDC_HIGH_RATIO: u8 = 1 << 1;
const CEA_EXTENSION: u8 = 0x02;
const VENDOR_BLOCK: u8 = 3;
const EXTENDED_BLOCK: u8 = 7;
const VIDEO_FORMAT_PREFERENCE: u8 = 13;
const HDMI_FORUM_SINK_CAPABILITY: u8 = 0x79;
const FRL_RATE_SHIFT: u8 = 4;
const DSC_1P2: u8 = 1 << 7;
const FRL_CODING: (u64, u64) = (18, 16);
const KILOBITS_PER_GIGABIT: u64 = 1_000_000;
const FULL_HD_VIC: u8 = 16;
const HD_VIC: u8 = 4;
const UHD_WIDTH: u32 = 3840;
const UHD_HEIGHT: u32 = 2160;
const UHD_HORIZONTAL_SYNC: u32 = 88;
const UHD_HORIZONTAL_BACK_PORCH: u32 = 296;
const UHD_VERTICAL_FRONT_PORCH: u32 = 8;
const UHD_VERTICAL_SYNC: u32 = 10;
const UHD_LINES: u32 = 2250;
const FORMATS: [Format; 10] = [
    Format::uhd(96, 594_000, 5280),
    Format::uhd(97, 594_000, 4400),
    Format::uhd(117, 1_188_000, 5280),
    Format::uhd(118, 1_188_000, 4400),
    Format::uhd_2(194, 1_188_000, (11_000, 4500)),
    Format::uhd_2(195, 1_188_000, (10_800, 4400)),
    Format::uhd_2(196, 1_188_000, (9000, 4400)),
    Format::uhd_2(197, 2_376_000, (11_000, 4500)),
    Format::uhd_2(198, 2_376_000, (10_800, 4400)),
    Format::uhd_2(199, 2_376_000, (9000, 4400)),
];
const HDMI_OUI: [u8; 3] = [0x03, 0x0c, 0x00];
const HDMI_FORUM_OUI: [u8; 3] = [0xd8, 0x5d, 0xc4];
const DEEP_COLOUR_30: u8 = 1 << 4;
const DEEP_COLOUR_36: u8 = 1 << 5;
const SCDC_PRESENT: u8 = 1 << 7;
const TMDS_STEP_KHZ: u32 = 5_000;
const LEGACY_MAX_TMDS_KHZ: u32 = 165_000;
const AVI_TYPE: u8 = 0x82;
const AVI_VERSION: u8 = 2;
const AVI_VERSION_LONG_VIC: u8 = 3;
const LONG_VIC: u8 = 128;
const AVI_LENGTH: u8 = 13;
const AUDIO_TYPE: u8 = 0x84;
const AUDIO_VERSION: u8 = 1;
const AUDIO_LENGTH: u8 = 10;
const AVI_ACTIVE_FORMAT_PRESENT: u8 = 1 << 4;
const AVI_UNDERSCAN: u8 = 2;
const AVI_FULL_RANGE: u8 = 2 << 2;
const AVI_SAME_AS_PICTURE: u8 = 8;
/// The highest TMDS character rate HDMI 1.4 runs without scrambling, in kHz.
pub const SCRAMBLING_ABOVE_KHZ: u32 = 340_000;
/// The sink's SCDC address on the DDC.
pub const SCDC_ADDRESS: u8 = 0x54;
/// The SCDC register that takes the source's version.
pub const SCDC_SOURCE_VERSION: u8 = 0x02;
/// The SCDC register that shows the sink's descrambler locked.
pub const SCDC_SCRAMBLER_STATUS: u8 = 0x21;
/// The bit of [`SCDC_SCRAMBLER_STATUS`] that is set once the sink descrambles.
pub const SCRAMBLING_DETECTED: u8 = 1 << 0;

/// Whether a link at `tmds_khz` needs scrambling.
pub fn needs_scrambling(tmds_khz: u32) -> bool {
    tmds_khz > SCRAMBLING_ABOVE_KHZ
}

/// Whether `sink` takes `tmds_khz`: within its limit, and with SCDC when the rate needs
/// scrambling.
pub fn sink_takes(sink: &HdmiSink, tmds_khz: u32) -> bool {
    tmds_khz <= sink.tmds_limit_khz() && (!needs_scrambling(tmds_khz) || sink.scdc)
}

/// The mode to show: the first of the sink's `preferred` ones that `fits`, else Full HD or HD at
/// 60 Hz, which nearly every HDMI sink takes.
pub fn mode_for(
    preferred: impl IntoIterator<Item = crate::edid::Timing>,
    fits: impl Fn(&crate::edid::Timing) -> bool,
) -> Option<crate::edid::Timing> {
    preferred
        .into_iter()
        .chain([FULL_HD_60, HD_60])
        .find(|timing| fits(timing))
}

/// What the sink whose first EDID block is `base` takes, its extension block read with
/// `read_extension` (true when read).
pub fn sink_behind(
    base: &[u8],
    read_extension: impl FnOnce(&mut [u8; crate::edid::BLOCK_BYTES]) -> bool,
) -> HdmiSink {
    let mut extension = [0u8; crate::edid::BLOCK_BYTES];
    let read = extension_count(base) > 0 && read_extension(&mut extension);
    match read && adds_up(&extension) {
        true => hdmi_sink(&extension),
        false => HdmiSink::default(),
    }
}

fn adds_up(block: &[u8; crate::edid::BLOCK_BYTES]) -> bool {
    block.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte)) == 0
}

/// Tells the sink through `write` (an SCDC register and its value, true when written) that an
/// HDMI 2.0 source scrambles at the 1/40 TMDS bit clock ratio: whether both writes went out.
pub fn start_sink_scrambling(write: &mut dyn FnMut(u8, u8) -> bool) -> bool {
    let (register, value) = scdc_tmds_config(true);
    write(SCDC_SOURCE_VERSION, 1) && write(register, value)
}

/// The number of extension blocks a base block `block` announces.
pub fn extension_count(block: &[u8]) -> u8 {
    block.get(126).copied().unwrap_or(0)
}

/// The SCDC `TMDS_Config` value for scrambling and the 1/40 clock ratio above 340 MHz.
pub fn scdc_tmds_config(scrambling: bool) -> (u8, u8) {
    let value = match scrambling {
        true => SCDC_SCRAMBLING | SCDC_HIGH_RATIO,
        false => 0,
    };
    (SCDC_TMDS_CONFIG, value)
}

/// An HDMI 2.1 FRL link: its lanes (3 or 4) and each lane's rate in Gbit/s (3, 6, 8, 10, 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrlLink {
    pub lanes: u8,
    pub gigabits: u8,
}

/// The links of HDMI 2.1's FRL rate codes 1 to 6, slowest first.
pub const FRL_LINKS: [FrlLink; 6] = [
    FrlLink {
        lanes: 3,
        gigabits: 3,
    },
    FrlLink {
        lanes: 3,
        gigabits: 6,
    },
    FrlLink {
        lanes: 4,
        gigabits: 6,
    },
    FrlLink {
        lanes: 4,
        gigabits: 8,
    },
    FrlLink {
        lanes: 4,
        gigabits: 10,
    },
    FrlLink {
        lanes: 4,
        gigabits: 12,
    },
];

impl FrlLink {
    /// The link's rate in units of 100 MHz of the LC PLL: lanes times Gbit/s.
    pub fn rate(&self) -> u32 {
        u32::from(self.lanes) * u32::from(self.gigabits)
    }

    /// Its HDMI 2.1 rate code, as SCDC's `Config_1` and the HDMI Forum block give it: 1 to 6.
    pub fn code(&self) -> u8 {
        FRL_LINKS
            .iter()
            .position(|link| link == self)
            .map_or(0, |index| index as u8 + 1)
    }

    /// The link of rate code `code`, `None` for 0 (no FRL) and unknown codes.
    pub fn of_code(code: u8) -> Option<Self> {
        FRL_LINKS.get(usize::from(code).checked_sub(1)?).copied()
    }

    /// The next slower link, `None` below 3 Gbit/s on three lanes.
    pub fn slower(&self) -> Option<Self> {
        Self::of_code(self.code().checked_sub(1)?)
    }

    /// Whether it carries a picture of `pixel_khz` at `bits_per_pixel` after FRL's coding.
    pub fn carries(&self, pixel_khz: u32, bits_per_pixel: u32) -> bool {
        let picture = u64::from(pixel_khz) * u64::from(bits_per_pixel);
        let sent = picture * FRL_CODING.0 / FRL_CODING.1;
        sent <= u64::from(self.rate()) * KILOBITS_PER_GIGABIT
    }
}

/// The link FRL training starts at for a picture of `pixel_khz` at `bits_per_pixel`: the
/// sink's fastest, when it carries the picture.
pub fn frl_link_for(sink: &HdmiSink, pixel_khz: u32, bits_per_pixel: u32) -> Option<FrlLink> {
    FrlLink::of_code(sink.max_frl).filter(|link| link.carries(pixel_khz, bits_per_pixel))
}

/// The slowest link that still carries a picture of `pixel_khz` at `bits_per_pixel`: as low as
/// training may fall back.
pub fn slowest_frl_link_for(pixel_khz: u32, bits_per_pixel: u32) -> Option<FrlLink> {
    FRL_LINKS
        .into_iter()
        .find(|link| link.carries(pixel_khz, bits_per_pixel))
}

struct Format {
    vic: u8,
    clock_khz: u32,
    uhd_multiple: u32,
    total: (u32, u32),
}

impl Format {
    const fn uhd(vic: u8, clock_khz: u32, line: u32) -> Self {
        Self {
            vic,
            clock_khz,
            uhd_multiple: 1,
            total: (line, UHD_LINES),
        }
    }

    const fn uhd_2(vic: u8, clock_khz: u32, total: (u32, u32)) -> Self {
        Self {
            vic,
            clock_khz,
            uhd_multiple: 2,
            total,
        }
    }

    fn timing(&self) -> crate::edid::Timing {
        let of_uhd = |value: u32| value * self.uhd_multiple;
        let (width, height) = (of_uhd(UHD_WIDTH), of_uhd(UHD_HEIGHT));
        let horizontal_blank = self.total.0 - width;
        crate::edid::Timing {
            clock_khz: self.clock_khz,
            width,
            height,
            horizontal_blank,
            vertical_blank: self.total.1 - height,
            horizontal_sync_offset: horizontal_blank
                - of_uhd(UHD_HORIZONTAL_SYNC + UHD_HORIZONTAL_BACK_PORCH),
            horizontal_sync_width: of_uhd(UHD_HORIZONTAL_SYNC),
            vertical_sync_offset: of_uhd(UHD_VERTICAL_FRONT_PORCH),
            vertical_sync_width: of_uhd(UHD_VERTICAL_SYNC),
            horizontal_sync_positive: true,
            vertical_sync_positive: true,
        }
    }
}

/// The CTA-861 timing of video format `vic`, for HD and full HD at 60 Hz, the 3840 by 2160
/// formats at 50, 60, 100 and 120 Hz and the 7680 by 4320 ones from 24 to 60 Hz.
pub fn vic_timing(vic: u8) -> Option<crate::edid::Timing> {
    match vic {
        HD_VIC => Some(HD_60),
        FULL_HD_VIC => Some(FULL_HD_60),
        _ => FORMATS
            .iter()
            .find(|format| format.vic == vic)
            .map(Format::timing),
    }
}

/// The CTA-861 video format `timing` is, 0 when it is none this driver knows.
pub fn vic_of(timing: &crate::edid::Timing) -> u8 {
    match *timing {
        FULL_HD_60 => FULL_HD_VIC,
        HD_60 => HD_VIC,
        _ => FORMATS
            .iter()
            .find(|format| format.timing() == *timing)
            .map_or(0, |format| format.vic),
    }
}

/// What an HDMI sink's CEA extension says it takes (D787).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdmiSink {
    /// The highest TMDS character rate it states, in kHz.
    pub max_tmds_khz: Option<u32>,
    pub deep_colour_30: bool,
    pub deep_colour_36: bool,
    /// HDMI 2.0's status and control data channel, needed for scrambling.
    pub scdc: bool,
    /// Whether the sink takes HDMI (its HDMI vendor block is there), not DVI only.
    pub hdmi: bool,
    /// The FRL rate code of the fastest link it trains to, 0 for none.
    pub max_frl: u8,
    /// Whether it decodes DSC 1.2 over FRL.
    pub dsc_1p2: bool,
    /// The FRL rate code of the fastest link it takes compressed pictures on.
    pub dsc_max_frl: u8,
    /// Its DSC slice code: how many slices at which pixel rate it decodes.
    pub dsc_max_slices: u8,
    /// How many kilobytes of compressed line it buffers, less one.
    pub dsc_chunk_kilobytes: u8,
    /// The CTA video format its preference block names first, 0 for none.
    pub preferred_vic: u8,
}

impl Default for HdmiSink {
    fn default() -> Self {
        Self {
            max_tmds_khz: None,
            deep_colour_30: false,
            deep_colour_36: false,
            scdc: false,
            hdmi: false,
            max_frl: 0,
            dsc_1p2: false,
            dsc_max_frl: 0,
            dsc_max_slices: 0,
            dsc_chunk_kilobytes: 0,
            preferred_vic: 0,
        }
    }
}

impl HdmiSink {
    fn state_tmds_limit(&mut self, steps: Option<&u8>) {
        if let Some(&steps) = steps.filter(|&&steps| steps != 0) {
            let stated = u32::from(steps) * TMDS_STEP_KHZ;
            self.max_tmds_khz = self.max_tmds_khz.max(Some(stated));
        }
    }

    /// The highest TMDS character rate it may be driven at, in kHz: the one it states, never
    /// below what every HDMI sink takes, or without a statement what a link reaches unscrambled.
    pub fn tmds_limit_khz(&self) -> u32 {
        self.max_tmds_khz.map_or(SCRAMBLING_ABOVE_KHZ, |stated| {
            stated.max(LEGACY_MAX_TMDS_KHZ)
        })
    }

    /// The limit for deep colour, which a sink that states none takes only at legacy rates.
    pub fn deep_colour_limit_khz(&self) -> u32 {
        self.max_tmds_khz
            .unwrap_or_default()
            .max(LEGACY_MAX_TMDS_KHZ)
    }
}

/// The sink's HDMI and HDMI Forum vendor blocks in CEA extension block `extension`.
pub fn hdmi_sink(extension: &[u8]) -> HdmiSink {
    let mut sink = HdmiSink::default();
    if extension.first() != Some(&CEA_EXTENSION) || extension.len() < 4 {
        return sink;
    }
    let end = usize::from(extension[2]).clamp(4, extension.len());
    let mut at = 4;
    while at < end {
        let tag = extension[at] >> 5;
        let length = usize::from(extension[at] & 0x1f);
        let Some(block) = extension.get(at + 1..at + 1 + length) else {
            break;
        };
        if tag == VENDOR_BLOCK && block.len() >= 3 {
            if block[..3] == HDMI_OUI {
                sink.hdmi = true;
                if let Some(&flags) = block.get(5) {
                    sink.deep_colour_30 = flags & DEEP_COLOUR_30 != 0;
                    sink.deep_colour_36 = flags & DEEP_COLOUR_36 != 0;
                }
                sink.state_tmds_limit(block.get(6));
            }
            if block[..3] == HDMI_FORUM_OUI {
                read_hdmi_forum_block(block, &mut sink);
            }
        }
        if tag == EXTENDED_BLOCK {
            match block.first() {
                Some(&HDMI_FORUM_SINK_CAPABILITY) => read_hdmi_forum_block(block, &mut sink),
                Some(&VIDEO_FORMAT_PREFERENCE) if sink.preferred_vic == 0 => {
                    sink.preferred_vic = block.get(1).map_or(0, |&code| vic_of_reference(code));
                }
                _ => {}
            }
        }
        at += 1 + length;
    }
    sink
}

fn read_hdmi_forum_block(block: &[u8], sink: &mut HdmiSink) {
    sink.state_tmds_limit(block.get(4));
    sink.scdc = block.get(5).is_some_and(|flags| flags & SCDC_PRESENT != 0);
    sink.max_frl = block.get(6).map_or(0, |byte| byte >> FRL_RATE_SHIFT);
    sink.dsc_1p2 = block.get(10).is_some_and(|flags| flags & DSC_1P2 != 0);
    if let Some(&limits) = block.get(11) {
        sink.dsc_max_frl = limits >> FRL_RATE_SHIFT;
        sink.dsc_max_slices = limits & 0x0f;
    }
    sink.dsc_chunk_kilobytes = block.get(12).map_or(0, |byte| byte & 0x3f);
}

fn vic_of_reference(code: u8) -> u8 {
    match code {
        1..=127 | 193..=253 => code,
        _ => 0,
    }
}

fn checksummed<const N: usize>(mut frame: [u8; N]) -> [u8; N] {
    let sum = frame.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
    frame[3] = 0u8.wrapping_sub(sum);
    frame
}

/// The AVI infoframe for an RGB picture with CEA video code `vic` (0 for none), full range,
/// underscanned, as the source sends it: header, checksum, payload (D787).
pub fn avi_infoframe(vic: u8) -> [u8; 4 + AVI_LENGTH as usize] {
    let mut frame = [0u8; 4 + AVI_LENGTH as usize];
    let version = match vic < LONG_VIC {
        true => AVI_VERSION,
        false => AVI_VERSION_LONG_VIC,
    };
    frame[..3].copy_from_slice(&[AVI_TYPE, version, AVI_LENGTH]);
    frame[4] = AVI_ACTIVE_FORMAT_PRESENT | AVI_UNDERSCAN;
    frame[5] = AVI_SAME_AS_PICTURE;
    frame[6] = AVI_FULL_RANGE;
    frame[7] = vic;
    checksummed(frame)
}

/// The audio infoframe for `channels` channels of PCM whose format the stream itself gives
/// (D787), for the display audio codec to carry.
pub fn audio_infoframe(channels: u8) -> [u8; 4 + AUDIO_LENGTH as usize] {
    let mut frame = [0u8; 4 + AUDIO_LENGTH as usize];
    frame[..3].copy_from_slice(&[AUDIO_TYPE, AUDIO_VERSION, AUDIO_LENGTH]);
    frame[4] = channels.clamp(1, 8) - 1;
    checksummed(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_4k60_link_needs_a_sink_with_scdc() {
        let mut sink = HdmiSink {
            max_tmds_khz: Some(600_000),
            ..HdmiSink::default()
        };
        assert!(sink_takes(&sink, 297_000));
        assert!(!sink_takes(&sink, 594_000));
        sink.scdc = true;
        assert!(sink_takes(&sink, 594_000));
        assert!(!sink_takes(&sink, 650_000));
        assert_eq!(scdc_tmds_config(true), (0x20, 0x03));
    }

    #[test]
    fn a_mode_past_the_sink_s_or_the_source_s_limit_gives_way_to_full_hd() {
        let uhd_60 = vic_timing(97).unwrap();
        let stated = HdmiSink {
            max_tmds_khz: Some(300_000),
            scdc: true,
            ..HdmiSink::default()
        };
        let without_scdc = HdmiSink {
            max_tmds_khz: Some(600_000),
            ..HdmiSink::default()
        };
        for sink in [stated, without_scdc, HdmiSink::default()] {
            let shown = mode_for([uhd_60], |timing| sink_takes(&sink, timing.clock_khz));
            assert_eq!(shown, Some(FULL_HD_60));
        }
        assert!(!sink_takes(&stated, 320_000));
        assert_eq!(FULL_HD_60.refresh_mhz(), 60_000);
        assert_eq!(HD_60.refresh_mhz(), 60_000);
        assert_eq!(
            mode_for([uhd_60], |timing| timing.clock_khz <= 80_000),
            Some(HD_60)
        );
    }

    #[test]
    fn a_damaged_extension_block_is_not_believed() {
        let mut base = [0u8; 128];
        base[126] = 1;
        let mut extension = [0u8; 128];
        extension[..8].copy_from_slice(&[CEA_EXTENSION, 3, 9, 0, 0x64, 0x03, 0x0c, 0x00]);
        extension[127] = extension
            .iter()
            .fold(0u8, |sum, &byte| sum.wrapping_sub(byte));
        let behind = |extension: [u8; 128]| {
            sink_behind(&base, |out| {
                *out = extension;
                true
            })
        };
        assert!(behind(extension).hdmi);
        extension[20] ^= 1;
        assert_eq!(behind(extension), HdmiSink::default());
    }

    #[test]
    fn an_8k_format_is_twice_a_uhd_one_and_is_named_in_a_version_3_infoframe() {
        let timing = vic_timing(199).unwrap();
        assert_eq!((timing.width, timing.height), (7680, 4320));
        assert_eq!(timing.refresh_mhz(), 60_000);
        assert_eq!(timing.horizontal_sync_offset, 552);
        assert_eq!(vic_timing(196).unwrap().refresh_mhz(), 30_000);
        assert_eq!(vic_timing(194).unwrap().refresh_mhz(), 24_000);
        for vic in [4, 16, 96, 97, 117, 118, 194, 197, 199] {
            assert_eq!(vic_of(&vic_timing(vic).unwrap()), vic);
        }
        assert_eq!(avi_infoframe(199)[1], 3);
        assert_eq!(avi_infoframe(97)[1], 2);
        let sum = avi_infoframe(199)
            .iter()
            .fold(0u8, |sum, byte| sum.wrapping_add(*byte));
        assert_eq!(sum, 0);
    }

    #[test]
    fn a_hdmi_2_1_sink_offers_its_fastest_link_and_its_preferred_format() {
        let mut extension = [0u8; 128];
        extension[..4].copy_from_slice(&[CEA_EXTENSION, 3, 4 + 14 + 3, 0]);
        extension[4..18].copy_from_slice(&[
            0x6d, 0xd8, 0x5d, 0xc4, 1, 120, 0x80, 0x50, 0, 0, 0, 0x80, 0x47, 0x05,
        ]);
        extension[18..21].copy_from_slice(&[0xe2, VIDEO_FORMAT_PREFERENCE, 118]);
        let sink = hdmi_sink(&extension);
        assert!(sink.scdc && sink.dsc_1p2);
        assert_eq!(
            (sink.max_frl, sink.dsc_max_frl, sink.dsc_max_slices),
            (5, 4, 7)
        );
        assert_eq!(sink.preferred_vic, 118);
        let timing = vic_timing(118).unwrap();
        assert_eq!(timing.refresh_mhz(), 120_000);
        let link = frl_link_for(&sink, timing.clock_khz, 24).unwrap();
        assert_eq!((link.lanes, link.gigabits, link.code()), (4, 10, 5));
        assert_eq!(slowest_frl_link_for(timing.clock_khz, 24), Some(link));
        assert_eq!(link.slower(), FrlLink::of_code(4));
        assert!(!FrlLink::of_code(4).unwrap().carries(timing.clock_khz, 24));
    }
}
