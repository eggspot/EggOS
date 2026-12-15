//! What an HDMI sink takes, from its EDID's CEA extension, and the SCDC registers that switch
//! an HDMI 2.0 sink's descrambler on (#228): shared by every HDMI transmitter. Above a 340 MHz
//! TMDS character rate the sink must offer SCDC (its HDMI Forum vendor block says so) and gets
//! scrambling and the 1/40 TMDS bit clock ratio in its `TMDS_Config` register, at DDC address
//! 0x54; its `Scrambler_Status` register shows when it locked.

const SCDC_TMDS_CONFIG: u8 = 0x20;
const SCDC_SCRAMBLING: u8 = 1 << 0;
const SCDC_HIGH_RATIO: u8 = 1 << 1;
const CEA_EXTENSION: u8 = 0x02;
const VENDOR_BLOCK: u8 = 3;
const HDMI_OUI: [u8; 3] = [0x03, 0x0c, 0x00];
const HDMI_FORUM_OUI: [u8; 3] = [0xd8, 0x5d, 0xc4];
const DEEP_COLOUR_30: u8 = 1 << 4;
const DEEP_COLOUR_36: u8 = 1 << 5;
const SCDC_PRESENT: u8 = 1 << 7;
const TMDS_STEP_KHZ: u32 = 5_000;
const LEGACY_MAX_TMDS_KHZ: u32 = 165_000;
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
    let within = tmds_khz <= sink.max_tmds_khz.max(SCRAMBLING_ABOVE_KHZ);
    within && (!needs_scrambling(tmds_khz) || sink.scdc)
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

/// What an HDMI sink's CEA extension says it takes (D787).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HdmiSink {
    /// The highest TMDS character rate, in kHz.
    pub max_tmds_khz: u32,
    pub deep_colour_30: bool,
    pub deep_colour_36: bool,
    /// HDMI 2.0's status and control data channel, needed for scrambling.
    pub scdc: bool,
}

impl Default for HdmiSink {
    fn default() -> Self {
        Self {
            max_tmds_khz: LEGACY_MAX_TMDS_KHZ,
            deep_colour_30: false,
            deep_colour_36: false,
            scdc: false,
        }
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
                if let Some(&flags) = block.get(5) {
                    sink.deep_colour_30 = flags & DEEP_COLOUR_30 != 0;
                    sink.deep_colour_36 = flags & DEEP_COLOUR_36 != 0;
                }
                if let Some(&max) = block.get(6).filter(|&&max| max != 0) {
                    sink.max_tmds_khz = sink.max_tmds_khz.max(u32::from(max) * TMDS_STEP_KHZ);
                }
            }
            if block[..3] == HDMI_FORUM_OUI {
                if let Some(&max) = block.get(4).filter(|&&max| max != 0) {
                    sink.max_tmds_khz = sink.max_tmds_khz.max(u32::from(max) * TMDS_STEP_KHZ);
                }
                sink.scdc = block.get(5).is_some_and(|flags| flags & SCDC_PRESENT != 0);
            }
        }
        at += 1 + length;
    }
    sink
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_4k60_link_needs_a_sink_with_scdc() {
        let mut sink = HdmiSink {
            max_tmds_khz: 600_000,
            ..HdmiSink::default()
        };
        assert!(sink_takes(&sink, 297_000));
        assert!(!sink_takes(&sink, 594_000));
        sink.scdc = true;
        assert!(sink_takes(&sink, 594_000));
        assert!(!sink_takes(&sink, 650_000));
        assert_eq!(scdc_tmds_config(true), (0x20, 0x03));
    }
}
