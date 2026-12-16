//! Analog Devices' ADV7533 DSI-to-HDMI bridge (#224), as on the DragonBoard 410c, driven over
//! I2C: its main register map at the device tree's address, its CEC and DSI map and its EDID
//! map at addresses it is told. Powered up with hot-plug forced, it reads the screen's EDID
//! itself into its EDID map once asked for a segment; then its DSI receiver takes the lanes and
//! its timing generator the mode, and its HDMI side runs in DVI mode, or in HDMI mode with an
//! AVI InfoFrame for an HDMI sink (#229). Its I2S input takes 16-bit audio at 48 kHz, sent on
//! with N 6144, the CTS the mode's TMDS clock gives and an audio InfoFrame (#234).

use crate::i2c::I2cBus;

/// The device tree `compatible` string of the bridge.
pub const COMPATIBLE: &[u8] = b"adi,adv7533";

/// The fastest pixel clock the bridge takes, in kHz.
pub const FASTEST_KHZ: u32 = 80_000;

const CEC_ADDRESS: u8 = 0x3c;
const EDID_ADDRESS: u8 = 0x3f;
const POWER: u8 = 0x41;
const POWERED_DOWN: u8 = 1 << 6;
const EDID_MAP_ADDRESS: u8 = 0x43;
const INTERRUPTS: u8 = 0x96;
const EDID_READY: u8 = 1 << 2;
const PACKET_ENABLE_1: u8 = 0x44;
const AVI_PACKET: u8 = 1 << 4;
const INFOFRAME_UPDATE: u8 = 0x4a;
const AVI_HELD: u8 = 1 << 6;
const AVI_VERSION: u8 = 0x52;
const HDMI_CONFIG: u8 = 0xaf;
const HDMI_MODE: u8 = 1 << 1;
const EDID_SEGMENT: u8 = 0xc4;
const POWER_2: u8 = 0xd6;
const HOTPLUG_FORCED: u8 = 0xc0;
const HOTPLUG_SOURCE_MASK: u8 = 0xc0;
const CEC_MAP_ADDRESS: u8 = 0xe1;
const MAIN_FIXED: [(u8, u8); 6] = [
    (0x16, 0x20),
    (0x9a, 0xe0),
    (0xba, 0x70),
    (0xde, 0x82),
    (0xe4, 0x40),
    (0xe5, 0x80),
];
const CEC_FIXED: [(u8, u8); 5] = [
    (0x15, 0xd0),
    (0x17, 0xd0),
    (0x24, 0x20),
    (0x57, 0x11),
    (0x05, 0xc8),
];
const CLOCK_DIVIDER: u8 = 0x16;
const LANES: u8 = 0x1c;
const TIMING_GENERATOR: u8 = 0x27;
const TIMING_START: u8 = 0x28;
const DSI_ENABLE: u8 = 0x03;
const DSI_ON: u8 = 0x89;
const AUDIO_OFF: u8 = 0x55;
const EDID_CHUNK: usize = 14;
const AUDIO_N: u8 = 0x01;
const AUDIO_CTS: u8 = 0x07;
const AUDIO_SOURCE: u8 = 0x0a;
const AUDIO_SOURCE_MASK: u8 = 0x70;
const AUDIO_CONFIG: u8 = 0x0b;
const SPDIF_RECEIVER: u8 = 1 << 7;
const BIT_CLOCK_INVERTED: u8 = 1 << 6;
const I2S_CONFIG: u8 = 0x0c;
const I2S_FORMAT_MASK: u8 = 0x03;
const I2S_0_ENABLED: u8 = 1 << 2;
const AUDIO_CONFIG_1: u8 = 0x12;
const NOT_COPYRIGHTED: u8 = 1 << 5;
const SAMPLE_LENGTH: u8 = 0x14;
const SAMPLE_LENGTH_MASK: u8 = 0x0f;
const SIXTEEN_BITS: u8 = 0x2;
const SAMPLE_RATE: u8 = 0x15;
const SAMPLE_RATE_MASK: u8 = 0xf0;
const FORTY_EIGHT_KHZ: u8 = 0x2 << 4;
const AUDIO_INFOFRAME_HELD: u8 = 1 << 5;
const AUDIO_INFOFRAME_VERSION: u8 = 0x70;
const AUDIO_PACKETS: u8 = 1 << 3 | 1 << 5 | 1 << 6;
const GENERAL_CONTROL: u8 = 0x4b;
const AV_MUTE_MASK: u8 = 1 << 7 | 1 << 6;
const AV_MUTE_CLEARED: u8 = 1 << 7;
const AUDIO_RATE_HZ: u64 = 48_000;
const AUDIO_N_48_KHZ: u32 = 6144;

/// Why the bridge did not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeError {
    Bus,
    NoScreen,
}

/// The bridge on a bus, at its main map's address.
#[derive(Debug)]
pub struct Adv7533<'a, B: I2cBus> {
    pub bus: &'a mut B,
    pub address: u8,
}

impl<B: I2cBus> Adv7533<'_, B> {
    fn write(
        &mut self,
        map: u8,
        register: u8,
        value: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), BridgeError> {
        self.bus
            .transfer(
                u16::from(map),
                false,
                &[register, value],
                &mut [],
                keep_waiting,
            )
            .map_err(|_| BridgeError::Bus)
    }

    fn read(
        &mut self,
        map: u8,
        register: u8,
        out: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), BridgeError> {
        self.bus
            .transfer(u16::from(map), false, &[register], out, keep_waiting)
            .map_err(|_| BridgeError::Bus)
    }

    fn update(
        &mut self,
        register: u8,
        mask: u8,
        value: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), BridgeError> {
        let mut current = [0u8];
        self.read(self.address, register, &mut current, keep_waiting)?;
        let updated = current[0] & !mask | value & mask;
        self.write(self.address, register, updated, keep_waiting)
    }

    /// Takes 16-bit I2S audio at 48 kHz with `channels` channels for the screen of a mode at
    /// `pixel_khz`: its N and CTS, the audio InfoFrame, its audio packets on and AV mute off.
    pub fn start_audio(
        &mut self,
        pixel_khz: u32,
        channels: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), BridgeError> {
        let main = self.address;
        let n = AUDIO_N_48_KHZ;
        let cts = (u64::from(pixel_khz) * 1000 * u64::from(n) / (128 * AUDIO_RATE_HZ)) as u32;
        for (first, value) in [(AUDIO_N, n), (AUDIO_CTS, cts)] {
            let bytes = [(value >> 16) as u8 & 0xf, (value >> 8) as u8, value as u8];
            for (index, byte) in bytes.into_iter().enumerate() {
                self.write(main, first + index as u8, byte, keep_waiting)?;
            }
        }
        let settings = [
            (AUDIO_SOURCE, AUDIO_SOURCE_MASK, 0),
            (AUDIO_CONFIG, BIT_CLOCK_INVERTED | SPDIF_RECEIVER, 0),
            (I2S_CONFIG, I2S_FORMAT_MASK | I2S_0_ENABLED, I2S_0_ENABLED),
            (SAMPLE_LENGTH, SAMPLE_LENGTH_MASK, SIXTEEN_BITS),
            (SAMPLE_RATE, SAMPLE_RATE_MASK, FORTY_EIGHT_KHZ),
            (INFOFRAME_UPDATE, AUDIO_INFOFRAME_HELD, AUDIO_INFOFRAME_HELD),
        ];
        for (register, mask, value) in settings {
            self.update(register, mask, value, keep_waiting)?;
        }
        let frame = super::hdmi_sink::audio_infoframe(channels);
        for (index, &byte) in frame.iter().skip(1).enumerate() {
            self.write(
                main,
                AUDIO_INFOFRAME_VERSION + index as u8,
                byte,
                keep_waiting,
            )?;
        }
        let settings = [
            (INFOFRAME_UPDATE, AUDIO_INFOFRAME_HELD, 0),
            (PACKET_ENABLE_1, AUDIO_PACKETS, AUDIO_PACKETS),
            (AUDIO_CONFIG_1, NOT_COPYRIGHTED, NOT_COPYRIGHTED),
            (GENERAL_CONTROL, AV_MUTE_MASK, AV_MUTE_CLEARED),
        ];
        for (register, mask, value) in settings {
            self.update(register, mask, value, keep_waiting)?;
        }
        Ok(())
    }

    /// Powers the bridge up with hot-plug forced, its CEC and EDID maps at their usual
    /// addresses and its fixed settings in place.
    pub fn power_up(&mut self, keep_waiting: &mut dyn FnMut() -> bool) -> Result<(), BridgeError> {
        let main = self.address;
        self.write(main, CEC_MAP_ADDRESS, CEC_ADDRESS << 1, keep_waiting)?;
        self.write(main, EDID_MAP_ADDRESS, EDID_ADDRESS << 1, keep_waiting)?;
        self.update(POWER, POWERED_DOWN, 0, keep_waiting)?;
        self.update(POWER_2, HOTPLUG_SOURCE_MASK, HOTPLUG_FORCED, keep_waiting)?;
        for (register, value) in MAIN_FIXED {
            self.write(main, register, value, keep_waiting)?;
        }
        for (register, value) in CEC_FIXED {
            self.write(CEC_ADDRESS, register, value, keep_waiting)?;
        }
        Ok(())
    }

    /// Reads the screen's EDID block `block` (0 the base block, 1 its first extension) into
    /// `out`: the bridge fetches the first segment into its EDID map, then the map is read.
    pub fn read_edid(
        &mut self,
        block: u8,
        out: &mut [u8; crate::edid::BLOCK_BYTES],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), BridgeError> {
        let main = self.address;
        self.write(main, INTERRUPTS, EDID_READY, keep_waiting)?;
        self.write(main, EDID_SEGMENT, 0, keep_waiting)?;
        loop {
            let mut interrupts = [0u8];
            self.read(main, INTERRUPTS, &mut interrupts, keep_waiting)?;
            if interrupts[0] & EDID_READY != 0 {
                self.write(main, INTERRUPTS, EDID_READY, keep_waiting)?;
                break;
            }
            if !keep_waiting() {
                return Err(BridgeError::NoScreen);
            }
        }
        let first = usize::from(block.min(1)) * crate::edid::BLOCK_BYTES;
        for (index, chunk) in out.chunks_mut(EDID_CHUNK).enumerate() {
            let offset = (first + index * EDID_CHUNK) as u8;
            self.read(EDID_ADDRESS, offset, chunk, keep_waiting)?;
        }
        Ok(())
    }

    /// Switches the HDMI side to HDMI mode and sends AVI InfoFrame `avi` (as the source builds
    /// it: type, version, length, checksum, payload), held while it changes.
    pub fn send_hdmi(
        &mut self,
        avi: &[u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), BridgeError> {
        let main = self.address;
        self.update(INFOFRAME_UPDATE, AVI_HELD, AVI_HELD, keep_waiting)?;
        for (index, &byte) in avi.iter().skip(1).enumerate() {
            self.write(main, AVI_VERSION + index as u8, byte, keep_waiting)?;
        }
        self.update(INFOFRAME_UPDATE, AVI_HELD, 0, keep_waiting)?;
        self.update(PACKET_ENABLE_1, AVI_PACKET, AVI_PACKET, keep_waiting)?;
        self.update(HDMI_CONFIG, HDMI_MODE, HDMI_MODE, keep_waiting)
    }

    /// Takes `timing` on `lanes` DSI lanes (2 to 4) through its timing generator and sends it
    /// in DVI mode.
    pub fn start(
        &mut self,
        timing: &crate::edid::Timing,
        lanes: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), BridgeError> {
        let lanes = lanes.clamp(2, 4);
        let divider = [6u8, 4, 3][usize::from(lanes - 2)];
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let h_back =
            timing.horizontal_blank - timing.horizontal_sync_offset - timing.horizontal_sync_width;
        let v_back =
            timing.vertical_blank - timing.vertical_sync_offset - timing.vertical_sync_width;
        let values = [
            h_total,
            timing.horizontal_sync_width,
            timing.horizontal_sync_offset,
            h_back,
            v_total,
            timing.vertical_sync_width,
            timing.vertical_sync_offset,
            v_back,
        ];
        self.write(CEC_ADDRESS, CLOCK_DIVIDER, divider << 3, keep_waiting)?;
        for (index, value) in values.into_iter().enumerate() {
            let register = TIMING_START + 2 * index as u8;
            self.write(CEC_ADDRESS, register, (value >> 4) as u8, keep_waiting)?;
            self.write(CEC_ADDRESS, register + 1, (value << 4) as u8, keep_waiting)?;
        }
        self.write(CEC_ADDRESS, LANES, lanes << 4, keep_waiting)?;
        for value in [0xcb, 0x8b, 0xcb] {
            self.write(CEC_ADDRESS, TIMING_GENERATOR, value, keep_waiting)?;
        }
        self.write(CEC_ADDRESS, DSI_ENABLE, DSI_ON, keep_waiting)?;
        self.write(CEC_ADDRESS, AUDIO_OFF, 0, keep_waiting)?;
        for (register, value) in CEC_FIXED {
            self.write(CEC_ADDRESS, register, value, keep_waiting)?;
        }
        self.update(HDMI_CONFIG, HDMI_MODE, 0, keep_waiting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i2c::I2cError;

    #[derive(Default)]
    struct FakeBus {
        writes: Vec<(u16, Vec<u8>)>,
        reads: Vec<u8>,
    }

    impl I2cBus for FakeBus {
        fn transfer(
            &mut self,
            address: u16,
            _: bool,
            write: &[u8],
            read: &mut [u8],
            _: &mut dyn FnMut() -> bool,
        ) -> Result<(), I2cError> {
            if read.is_empty() {
                self.writes.push((address, write.to_vec()));
            }
            for byte in read.iter_mut() {
                *byte = if self.reads.is_empty() {
                    0
                } else {
                    self.reads.remove(0)
                };
            }
            Ok(())
        }
    }

    #[test]
    fn the_timing_goes_to_the_cec_map_in_twelve_bit_halves() {
        let mut bus = FakeBus::default();
        let mut bridge = Adv7533 {
            bus: &mut bus,
            address: 0x39,
        };
        let timing = crate::edid::Timing {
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
        bridge.start(&timing, 4, &mut || false).unwrap();
        assert!(bus.writes.contains(&(0x3c, vec![0x16, 3 << 3])));
        assert!(bus.writes.contains(&(0x3c, vec![0x28, (1650 >> 4) as u8])));
        assert!(
            bus.writes
                .contains(&(0x3c, vec![0x29, (1650u32 << 4) as u8]))
        );
        assert!(bus.writes.contains(&(0x3c, vec![0x1c, 4 << 4])));
    }

    #[test]
    fn hdmi_mode_sends_the_avi_infoframe_from_its_version_byte_on() {
        let mut bus = FakeBus::default();
        let mut bridge = Adv7533 {
            bus: &mut bus,
            address: 0x39,
        };
        let avi = crate::gpu::hdmi_sink::avi_infoframe(0);
        bridge.send_hdmi(&avi, &mut || false).unwrap();
        assert!(bus.writes.contains(&(0x39, vec![AVI_VERSION, 2])));
        assert!(bus.writes.contains(&(0x39, vec![AVI_VERSION + 1, 13])));
        assert!(bus.writes.contains(&(0x39, vec![HDMI_CONFIG, HDMI_MODE])));
    }

    #[test]
    fn audio_takes_n_and_cts_for_the_mode_and_its_infoframe() {
        let mut bus = FakeBus::default();
        let mut bridge = Adv7533 {
            bus: &mut bus,
            address: 0x39,
        };
        bridge.start_audio(148_500, 2, &mut || false).unwrap();
        assert!(bus.writes.contains(&(0x39, vec![AUDIO_N + 1, 0x18])));
        assert!(bus.writes.contains(&(0x39, vec![AUDIO_N + 2, 0x00])));
        assert!(bus.writes.contains(&(0x39, vec![AUDIO_CTS, 0x02])));
        assert!(bus.writes.contains(&(0x39, vec![AUDIO_CTS + 1, 0x44])));
        assert!(bus.writes.contains(&(0x39, vec![AUDIO_CTS + 2, 0x14])));
        assert!(
            bus.writes
                .contains(&(0x39, vec![AUDIO_INFOFRAME_VERSION + 1, 10]))
        );
        assert!(
            bus.writes
                .contains(&(0x39, vec![AUDIO_INFOFRAME_VERSION + 3, 1]))
        );
    }

    #[test]
    fn the_edid_is_read_from_its_own_map_once_ready() {
        let mut bus = FakeBus {
            reads: vec![EDID_READY],
            ..FakeBus::default()
        };
        let mut bridge = Adv7533 {
            bus: &mut bus,
            address: 0x39,
        };
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        bridge.read_edid(0, &mut block, &mut || false).unwrap();
        assert!(bus.writes.contains(&(0x39, vec![EDID_SEGMENT, 0])));
    }
}
