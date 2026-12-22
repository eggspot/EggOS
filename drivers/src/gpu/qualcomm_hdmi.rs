//! Qualcomm's HDMI transmitter beside the MDP5 (#198): its DDC engine reads the screen's EDID,
//! and its timing registers take the screen's mode before it is switched on in DVI mode. The
//! DDC engine queues up to four transactions with their bytes in one data buffer, runs them on
//! `GO` and raises `SW_DONE`; a read's bytes are then read back from the buffer at the index
//! after the transaction's address byte. Above 340 MHz the transmitter runs its newer data path
//! with the scrambler on, in HDMI mode, once the screen took scrambling over SCDC (#237). A
//! screen that takes HDMI gets the picture's infoframe and the audio packets too: 48 kHz stereo
//! from the audio DSP's HDMI port, with its clock regeneration values and infoframe (#238).

use super::hdmi_sink;
use crate::io::RegisterIo;

/// The device tree `compatible` string of the MSM8996's transmitter.
pub const COMPATIBLE: &[u8] = b"qcom,hdmi-tx-8996";

const CONTROL: usize = 0x000;
const ENABLED: u32 = 1 << 0;
const HDMI_MODE: u32 = 1 << 1;
const MICROSECOND_TIMER: usize = 0x208;
const TIMER_AT_19_2_MHZ: u32 = 0x0001_001b;
const HOT_PLUG_STATUS: usize = 0x250;
const CABLE_DETECTED: u32 = 1 << 1;
const HOT_PLUG_CONTROL: usize = 0x258;
const HOT_PLUG_ENABLED: u32 = 1 << 28;
const HOT_PLUG_DEBOUNCE: u32 = 0x1fff;
const DDC_CONTROL: usize = 0x20c;
const DDC_GO: u32 = 1 << 0;
const DDC_SOFT_RESET: u32 = 1 << 1;
const DDC_STATUS_RESET: u32 = 1 << 3;
const DDC_TRANSACTIONS_SHIFT: u32 = 20;
const DDC_INTERRUPT: usize = 0x214;
const DDC_DONE: u32 = 1 << 0;
const DDC_ACKNOWLEDGE: u32 = 1 << 1;
const DDC_DONE_MASK: u32 = 1 << 2;
const DDC_STATUS: usize = 0x218;
const DDC_NACK_SHIFT: u32 = 12;
const DDC_SPEED: usize = 0x220;
const DDC_PRESCALE_10_THRESHOLD_2: u32 = 10 << 16 | 2;
const DDC_SETUP: usize = 0x224;
const DDC_TIMEOUT: u32 = 0xff << 24;
const TRANSACTIONS: usize = 0x228;
const TRANSACTION_READ: u32 = 1 << 0;
const TRANSACTION_START: u32 = 1 << 12;
const TRANSACTION_STOP: u32 = 1 << 13;
const TRANSACTION_COUNT_SHIFT: u32 = 16;
const DDC_DATA: usize = 0x238;
const DATA_READ: u32 = 1 << 0;
const DATA_SHIFT: u32 = 8;
const DATA_INDEX_SHIFT: u32 = 16;
const DATA_INDEX_WRITE: u32 = 1 << 31;
const DDC_REFERENCE: usize = 0x27c;
const REFERENCE_TIMER_27: u32 = 1 << 16 | 27;
const ACTIVE_HSYNC: usize = 0x2b4;
const ACTIVE_VSYNC: usize = 0x2b8;
const VSYNC_ACTIVE_FIELD_2: usize = 0x2bc;
const TOTAL: usize = 0x2c0;
const VSYNC_TOTAL_FIELD_2: usize = 0x2c4;
const FRAME_CONTROL: usize = 0x2c8;
const VSYNC_LOW: u32 = 1 << 28;
const HSYNC_LOW: u32 = 1 << 29;
const EDID_ADDRESS: u32 = 0x50;
const SCDC_ADDRESS: u32 = 0x54;
const AUDIO_PACKETS: usize = 0x020;
const SEND_SAMPLES: u32 = 1 << 0;
const CLOCK_REGENERATION: usize = 0x024;
const REGENERATION_CONTINUOUS: u32 = 1 << 0;
const REGENERATION_SEND: u32 = 1 << 1;
const REGENERATION_FOR_48_KHZ: u32 = 3 << 4;
const REGENERATION_FROM_REGISTERS: u32 = 1 << 8;
const REGENERATION_MULTIPLIER_1: u32 = 1 << 16;
const REGENERATION_AUDIO_FIRST: u32 = 1 << 31;
const BLANKING_PACKETS: usize = 0x028;
const GENERAL_CONTROL_EVERY_FRAME: u32 = 1 << 4 | 1 << 5;
const INFOFRAMES: usize = 0x02c;
const AVI_EVERY_FRAME: u32 = 1 << 0 | 1 << 1;
const AUDIO_INFOFRAME_EVERY_FRAME: u32 = 1 << 4 | 1 << 5;
const AUDIO_INFOFRAME_FROM_REGISTERS: u32 = 1 << 6;
const AUDIO_INFOFRAME_UPDATE: u32 = 1 << 7;
const INFOFRAME_LINES: usize = 0x030;
const AVI_LINE_2: u32 = 2;
const GENERAL_CONTROL: usize = 0x040;
const AUDIO_LAYOUT: usize = 0x044;
const LAYOUT_STEREO: u32 = 1 << 0;
const AVI_INFO: usize = 0x06c;
const CTS_FOR_48_KHZ: usize = 0x0d4;
const CTS_SHIFT: u32 = 12;
const N_FOR_48_KHZ: usize = 0x0d8;
const N_AT_48_KHZ: u32 = 6144;
const AUDIO_INFO: usize = 0x0e4;
const AUDIO_CONFIG: usize = 0x1d0;
const AUDIO_ENGINE_ON: u32 = 1 << 0;
const FIFO_WATERMARK_4: u32 = 4 << 4;
const AUDIO_INTERRUPTS: usize = 0x2cc;
const ACKNOWLEDGE_UNDERRUN_AND_DROP: u32 = 1 << 0 | 1 << 2;
const STEREO: u8 = 2;
const SCRAMBLER_ON: u32 = 1 << 28;
const NEW_DATA_PATH: u32 = 1 << 31;

/// Why a DDC read failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DdcError {
    /// The engine never finished.
    TimedOut,
    /// The screen did not acknowledge.
    NoSink,
}

/// One transmitter, through its registers in `regs`.
#[derive(Debug)]
pub struct QualcommHdmi<R: RegisterIo> {
    regs: R,
}

impl<R: RegisterIo> QualcommHdmi<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    /// Starts the hot-plug line's sensing, the transmitter's clocks on.
    pub fn enable_hot_plug(&self) {
        self.regs.write32(MICROSECOND_TIMER, TIMER_AT_19_2_MHZ);
        self.regs.write32(HOT_PLUG_CONTROL, HOT_PLUG_DEBOUNCE);
        self.regs
            .write32(HOT_PLUG_CONTROL, HOT_PLUG_DEBOUNCE | HOT_PLUG_ENABLED);
    }

    /// Whether a screen holds the hot-plug line up, its sensing on.
    pub fn hot_plugged(&self) -> bool {
        self.regs.read32(HOT_PLUG_STATUS) & CABLE_DETECTED != 0
    }

    /// Turns the transmitter's output off.
    pub fn disable(&self) {
        self.regs.write32(CONTROL, HDMI_MODE);
    }

    fn queue(&self, byte: u32, first: bool) {
        let mut data = byte << DATA_SHIFT;
        if first {
            data |= DATA_INDEX_WRITE;
        }
        self.regs.write32(DDC_DATA, data);
    }

    fn ready_ddc(&self) {
        let control = self.regs.read32(CONTROL);
        self.regs.write32(CONTROL, control | ENABLED);
        self.regs.write32(MICROSECOND_TIMER, TIMER_AT_19_2_MHZ);
        self.regs.write32(DDC_CONTROL, DDC_STATUS_RESET);
        self.regs.write32(DDC_CONTROL, DDC_SOFT_RESET);
        self.regs.write32(DDC_SPEED, DDC_PRESCALE_10_THRESHOLD_2);
        self.regs.write32(DDC_SETUP, DDC_TIMEOUT);
        self.regs.write32(DDC_REFERENCE, REFERENCE_TIMER_27);
        self.regs
            .write32(DDC_INTERRUPT, DDC_ACKNOWLEDGE | DDC_DONE_MASK);
    }

    fn run_ddc(
        &self,
        transactions: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), DdcError> {
        self.regs.write32(
            DDC_CONTROL,
            (transactions - 1) << DDC_TRANSACTIONS_SHIFT | DDC_GO,
        );
        loop {
            let interrupt = self.regs.read32(DDC_INTERRUPT);
            if interrupt & DDC_DONE_MASK != 0 && interrupt & DDC_DONE != 0 {
                self.regs.write32(DDC_INTERRUPT, DDC_ACKNOWLEDGE);
                break;
            }
            if !keep_waiting() {
                return Err(DdcError::TimedOut);
            }
            core::hint::spin_loop();
        }
        let refusals = (1 << transactions) - 1;
        match self.regs.read32(DDC_STATUS) >> DDC_NACK_SHIFT & refusals {
            0 => Ok(()),
            _ => Err(DdcError::NoSink),
        }
    }

    /// Writes `value` to the sink's SCDC register `register` over the DDC.
    pub fn write_scdc(
        &self,
        register: u8,
        value: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), DdcError> {
        self.ready_ddc();
        self.queue(SCDC_ADDRESS << 1, true);
        self.queue(u32::from(register), false);
        self.queue(u32::from(value), false);
        self.regs.write32(
            TRANSACTIONS,
            2 << TRANSACTION_COUNT_SHIFT | TRANSACTION_START | TRANSACTION_STOP,
        );
        self.run_ddc(1, keep_waiting)
    }

    /// Reads EDID block `block` (0 or 1) into `out` over the DDC.
    pub fn read_edid(
        &self,
        block: u8,
        out: &mut [u8; crate::edid::BLOCK_BYTES],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), DdcError> {
        self.ready_ddc();
        let offset = u32::from(block) * crate::edid::BLOCK_BYTES as u32;
        self.queue(EDID_ADDRESS << 1, true);
        self.queue(offset, false);
        self.regs.write32(
            TRANSACTIONS,
            1 << TRANSACTION_COUNT_SHIFT | TRANSACTION_START,
        );
        self.queue(EDID_ADDRESS << 1 | 1, false);
        let read_index = 3;
        self.regs.write32(
            TRANSACTIONS + 4,
            (out.len() as u32) << TRANSACTION_COUNT_SHIFT
                | TRANSACTION_READ
                | TRANSACTION_START
                | TRANSACTION_STOP,
        );
        self.run_ddc(2, keep_waiting)?;
        self.regs.write32(
            DDC_DATA,
            DATA_READ | read_index << DATA_INDEX_SHIFT | DATA_INDEX_WRITE,
        );
        self.regs.read32(DDC_DATA);
        for byte in out.iter_mut() {
            *byte = (self.regs.read32(DDC_DATA) >> DATA_SHIFT) as u8;
        }
        Ok(())
    }

    /// Sets the transmitter's timing to `timing`, progressive.
    pub fn set_mode(&self, timing: &crate::edid::Timing) {
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let h_start = h_total - timing.width - timing.horizontal_sync_offset;
        let v_start = v_total - timing.height - timing.vertical_sync_offset - 1;
        let mut frame = 0;
        if !timing.horizontal_sync_positive {
            frame |= HSYNC_LOW;
        }
        if !timing.vertical_sync_positive {
            frame |= VSYNC_LOW;
        }
        let writes = [
            (TOTAL, (v_total - 1) << 16 | (h_total - 1)),
            (ACTIVE_HSYNC, (h_start + timing.width) << 16 | h_start),
            (ACTIVE_VSYNC, (v_start + timing.height) << 16 | v_start),
            (VSYNC_TOTAL_FIELD_2, 0),
            (VSYNC_ACTIVE_FIELD_2, 0),
            (FRAME_CONTROL, frame),
        ];
        for (register, value) in writes {
            self.regs.write32(register, value);
        }
    }

    /// Switches the transmitter on in DVI mode: no infoframes, no audio.
    pub fn enable_dvi(&self) {
        self.regs.write32(CONTROL, ENABLED | HDMI_MODE);
        self.regs.write32(CONTROL, ENABLED);
    }

    /// Switches the transmitter on in HDMI mode, for a link up to 340 MHz to a screen that takes
    /// HDMI.
    pub fn enable_hdmi(&self) {
        self.regs.write32(CONTROL, ENABLED | HDMI_MODE);
    }

    /// Sends the infoframes for the picture at `timing` and the packets of 48 kHz stereo sound
    /// with every frame, the transmitter on in HDMI mode.
    pub fn start_packets(&self, timing: &crate::edid::Timing) {
        let avi = hdmi_sink::avi_infoframe(hdmi_sink::vic_of(timing));
        let mut avi_words = [0u8; 16];
        avi_words[..avi.len() - 3].copy_from_slice(&avi[3..]);
        avi_words[15] = avi[1];
        for (index, word) in avi_words.chunks_exact(4).enumerate() {
            let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            self.regs.write32(AVI_INFO + 4 * index, word);
        }
        let audio = hdmi_sink::audio_infoframe(STEREO);
        let first = u32::from_le_bytes([audio[3], audio[4], audio[5], audio[6]]);
        let second = u32::from(audio[7]) | u32::from(audio[8]) << 8;
        let writes = [
            (INFOFRAME_LINES, AVI_LINE_2),
            (AUDIO_INFO, first),
            (AUDIO_INFO + 4, second),
            (GENERAL_CONTROL, 0),
            (CTS_FOR_48_KHZ, timing.clock_khz << CTS_SHIFT),
            (N_FOR_48_KHZ, N_AT_48_KHZ),
            (AUDIO_LAYOUT, LAYOUT_STEREO),
            (
                CLOCK_REGENERATION,
                REGENERATION_CONTINUOUS
                    | REGENERATION_SEND
                    | REGENERATION_FOR_48_KHZ
                    | REGENERATION_FROM_REGISTERS
                    | REGENERATION_MULTIPLIER_1
                    | REGENERATION_AUDIO_FIRST,
            ),
            (BLANKING_PACKETS, GENERAL_CONTROL_EVERY_FRAME),
            (AUDIO_PACKETS, SEND_SAMPLES),
            (
                INFOFRAMES,
                AVI_EVERY_FRAME
                    | AUDIO_INFOFRAME_EVERY_FRAME
                    | AUDIO_INFOFRAME_FROM_REGISTERS
                    | AUDIO_INFOFRAME_UPDATE,
            ),
            (AUDIO_INTERRUPTS, ACKNOWLEDGE_UNDERRUN_AND_DROP),
            (AUDIO_CONFIG, FIFO_WATERMARK_4 | AUDIO_ENGINE_ON),
        ];
        for (register, value) in writes {
            self.regs.write32(register, value);
        }
    }

    /// Whether the transmitter sends sound to the screen, its clocks on: it is on in HDMI mode
    /// with its audio engine running.
    pub fn carries_audio(&self) -> bool {
        let on = ENABLED | HDMI_MODE;
        self.regs.read32(CONTROL) & on == on
            && self.regs.read32(AUDIO_CONFIG) & AUDIO_ENGINE_ON != 0
    }

    /// Switches the transmitter on in HDMI mode with its scrambler, as a link above 340 MHz
    /// needs, the sink told over SCDC first.
    pub fn enable_scrambled(&self) {
        let control = ENABLED | HDMI_MODE | NEW_DATA_PATH;
        self.regs.write32(CONTROL, control);
        self.regs.write32(CONTROL, control | SCRAMBLER_ON);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn an_scdc_write_is_one_transaction_and_a_refusal_is_no_sink() {
        let regs = FakeRegs::default();
        regs.script_reads(DDC_INTERRUPT, &[DDC_DONE | DDC_DONE_MASK; 2]);
        regs.script_reads(DDC_STATUS, &[0, 1 << DDC_NACK_SHIFT]);
        let hdmi = QualcommHdmi::new(regs);
        hdmi.write_scdc(0x20, 0x03, &mut || false).unwrap();
        let writes = hdmi.regs.writes();
        assert!(writes.contains(&(DDC_DATA, 0xa8 << DATA_SHIFT | DATA_INDEX_WRITE)));
        assert!(writes.contains(&(DDC_DATA, 0x03 << DATA_SHIFT)));
        assert_eq!(writes.last(), Some(&(DDC_INTERRUPT, DDC_ACKNOWLEDGE)));
        assert!(writes.contains(&(DDC_CONTROL, DDC_GO)));
        assert_eq!(
            hdmi.write_scdc(0x20, 0x03, &mut || false),
            Err(DdcError::NoSink)
        );
        hdmi.enable_scrambled();
        assert_eq!(hdmi.regs.writes().last(), Some(&(CONTROL, 0x9000_0003)));
    }

    #[test]
    fn an_edid_read_writes_the_offset_then_reads_the_block_back_after_the_address() {
        let regs = FakeRegs::default();
        regs.script_reads(DDC_INTERRUPT, &[DDC_DONE | DDC_DONE_MASK]);
        let mut buffer = vec![0u32];
        buffer.extend((0..128u32).map(|byte| byte << DATA_SHIFT));
        regs.script_reads(DDC_DATA, &buffer);
        let hdmi = QualcommHdmi::new(regs);
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        hdmi.read_edid(1, &mut block, &mut || false).unwrap();
        assert_eq!(block[5], 5);
        assert_eq!(block[127], 127);
        let writes = hdmi.regs.writes();
        assert!(writes.contains(&(DDC_DATA, 0xa0 << 8 | DATA_INDEX_WRITE)));
        assert!(writes.contains(&(DDC_DATA, 128 << 8)));
        assert!(writes.contains(&(DDC_DATA, 0xa1 << 8)));
        assert!(writes.contains(&(TRANSACTIONS + 4, 128 << 16 | 1 | 1 << 12 | 1 << 13)));
        assert!(writes.contains(&(DDC_DATA, DATA_READ | 3 << 16 | DATA_INDEX_WRITE)));
    }

    #[test]
    fn a_full_hd_picture_goes_out_with_its_infoframes_and_48_khz_clock_values() {
        let timing = hdmi_sink::vic_timing(16).unwrap();
        let hdmi = QualcommHdmi::new(FakeRegs::default());
        hdmi.enable_hdmi();
        hdmi.start_packets(&timing);
        let writes = hdmi.regs.writes();
        let written = |register: usize| {
            let found = writes.iter().rfind(|(at, _)| *at == register);
            found.map(|&(_, value)| value)
        };
        let avi = hdmi_sink::avi_infoframe(16);
        assert_eq!(written(CONTROL), Some(3));
        assert_eq!(written(0x06c).map(|word| word as u8), Some(avi[3]));
        assert_eq!(written(0x070), Some(16));
        assert_eq!(written(0x078), Some(u32::from(avi[1]) << 24));
        assert_eq!(written(0x0d4), Some(148_500 << 12));
        assert_eq!(written(0x0d8), Some(6144));
        assert_eq!(written(0x0e4).map(|word| word >> 8 & 0xff), Some(1));
        assert_eq!(written(0x024), Some(0x8001_0133));
        assert_eq!(writes.last(), Some(&(0x1d0, 0x41)));
        hdmi.regs.script_reads(CONTROL, &[3, 1]);
        hdmi.regs.script_reads(AUDIO_CONFIG, &[0x41]);
        assert!(hdmi.carries_audio());
        assert!(!hdmi.carries_audio());
    }

    #[test]
    fn an_unanswered_read_is_no_sink_and_a_mode_sets_the_totals_and_sync_windows() {
        let regs = FakeRegs::default();
        regs.script_reads(DDC_INTERRUPT, &[DDC_DONE | DDC_DONE_MASK]);
        regs.script_reads(DDC_STATUS, &[1 << 13]);
        let hdmi = QualcommHdmi::new(regs);
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        assert_eq!(
            hdmi.read_edid(0, &mut block, &mut || false),
            Err(DdcError::NoSink)
        );
        let timing = crate::edid::Timing {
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
        };
        hdmi.set_mode(&timing);
        let writes = hdmi.regs.writes();
        assert!(writes.contains(&(TOTAL, 1124 << 16 | 2199)));
        assert!(writes.contains(&(ACTIVE_HSYNC, 2112 << 16 | 192)));
        assert!(writes.contains(&(ACTIVE_VSYNC, 1120 << 16 | 40)));
        assert!(writes.contains(&(FRAME_CONTROL, 0)));
    }
}
