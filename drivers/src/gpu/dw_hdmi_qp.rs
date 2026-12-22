//! The DesignWare HDMI QP transmitter of the RK3588 (#223): its DDC master reads the screen's
//! EDID one byte at a time (the byte's address in the interface control register, a read
//! started, `OP_DONE` or `NACK_RCVD` raised in the second main unit's interrupt status), and its
//! link is switched to DVI with HDCP 2 bypassed. Unlike the older transmitter it takes no timing
//! of its own: the VOP2 drives it directly and the PHY's PLL sets the TMDS rate. Above 340 MHz
//! the sink's SCDC registers (at DDC address 0x54) turn on its descrambler and the 1/40 clock
//! ratio, and the transmitter's scrambler runs on an HDMI-mode link (#228).
//!
//! An HDMI 2.1 screen above the PHY's TMDS rates takes a Fixed Rate Link (#233): the transmitter
//! is switched to FRL on three or four lanes, then trains the link with the sink over SCDC. The
//! sink asks, lane by lane, for a training pattern, a stronger feed-forward equalisation or a
//! slower link; the transmitter sends the patterns, the PHY changes its equalisation or rate,
//! until every lane reports done and the sink says to start sending video. The sink may ask for
//! training again at any time, its picture muted meanwhile. A compressed picture (#237) is
//! announced in an extended metadata packet of six parts: the DSC picture parameter set, the
//! blanking of the uncompressed format, and the compressed bytes in a line.

use super::hdmi_dsc::CompressedPicture;
pub use super::hdmi_sink::FrlLink;
use crate::io::RegisterIo;

/// The device tree `compatible` string of the RK3588's transmitters.
pub const COMPATIBLE: &[u8] = b"rockchip,rk3588-dw-hdmi-qp";

const TIMER_BASE: usize = 0x80;
const TIMER_AT_428_MHZ: u32 = 428_571_429;
const DDC_SCL: usize = 0xe4;
const DDC_SCL_STANDARD: u32 = 0x085c_085c;
const DDC_CONTROL: usize = 0xec;
const DDC_RESET: u32 = 0x01;
const DDC_INTERFACE: usize = 0xf4;
const BYTE_ADDRESS_SHIFT: u32 = 12;
const BYTE_ADDRESS_MASK: u32 = 0xff << 12;
const TARGET_SHIFT: u32 = 5;
const TARGET_MASK: u32 = 0x7f << 5;
const OPERATION_MASK: u32 = 0x1e;
const READ: u32 = 1 << 2;
const WRITE: u32 = 1 << 1;
const DDC_WRITE_DATA: usize = 0xfc;
const GLOBAL_RESET_REQUEST: usize = 0x40;
const VIDEO_DATAPATH_RESET: u32 = 1 << 6;
const GLOBAL_DISABLE: usize = 0x44;
const VIDEO_DATAPATH_DISABLED: u32 = 1 << 6;
const TRAINING_PATTERNS: usize = 0x164;
const PATTERNS_IN_LANE_ORDER: u32 = 0xf;
const PACKETS_ENABLED: usize = 0xaa8;
const GENERAL_CONTROL_PACKETS: u32 = 1 << 3;
const COMPRESSION_PACKETS: u32 = 1 << 10;
const AVI_PACKETS: u32 = 1 << 13;
const PACKET_CONTROL: usize = 0xaac;
const PICTURE_MUTED: u32 = 1;
const PACKETS_AFTER_TRAINING: u32 = 2;
const PACKET_RATE: usize = 0xa9c;
const AVI_EVERY_SECOND_FIELD: u32 = 1 << 12;
const AVI_PACKET: usize = 0xbe0;
const COMPRESSION_PACKET: usize = 0xd20;
const COMPRESSION_PARTS: usize = 6;
const PART_STRIDE: usize = 0x20;
const PART_WORDS: usize = 7;
const PART_FIRST: u32 = 0x80;
const PART_LAST: u32 = 0x40;
const NEW_SYNCHRONOUS_VIDEO_DATA: u8 = 1 << 7 | 1 << 2 | 1 << 1;
const COMPRESSION_DATA_BYTES: u8 = 136;
const COMPRESSION_HEADER_BYTES: usize = 7;
const FRL: u32 = 1 << 0;
const FRL_FOUR_LANES: u32 = 1 << 8;
const SCDC_SINK_VERSION: u8 = 0x01;
const SCDC_SOURCE_VERSION: u8 = 0x02;
const SCDC_UPDATE: u8 = 0x10;
const SOURCE_TEST_UPDATE: u8 = 1 << 3;
const FLT_START: u8 = 1 << 4;
const FLT_UPDATE: u8 = 1 << 5;
const SCDC_CONFIG_0: u8 = 0x30;
const SCDC_CONFIG_1: u8 = 0x31;
const FFE_LEVELS_SHIFT: u8 = 4;
const SCDC_SOURCE_TEST: u8 = 0x35;
const NO_TIMEOUT: u8 = 1 << 5;
const FFE_MODE_SHIFT: u8 = 1;
const SCDC_STATUS_0: u8 = 0x40;
const FLT_READY: u8 = 1 << 6;
const SCDC_LANES_0_1: u8 = 0x41;
const SCDC_LANES_2_3: u8 = 0x42;
const LANE_DONE: u8 = 0x0;
const LANE_FASTER_FFE: u8 = 0xe;
const LANE_SLOWER_RATE: u8 = 0xf;
const ALL_FFE: u8 = 0x3;
const MOST_FFE_LEVEL: u8 = 3;
const READY_POLLS: u32 = 20;
const READY_POLL_MICROSECONDS: u32 = 20_000;
const TRAINING_POLLS: u32 = 4_000;
const TRAINING_POLL_MICROSECONDS: u32 = 500;
const SCRAMBLER: usize = 0x960;
const SCRAMBLER_ON: u32 = 1 << 0;
const FAST_MODE: u32 = 1 << 0;
const DDC_READ_DATA: usize = 0x10c;
const HDCP2_LOGIC: usize = 0x8e0;
const HDCP2_BYPASS: u32 = 1 << 0;
const LINK: usize = 0x968;
const DVI: u32 = 1 << 4;
const MAIN_0_MASK: usize = 0x3014;
const MAIN_1_STATUS: usize = 0x3020;
const MAIN_1_MASK: usize = 0x3024;
const MAIN_1_CLEAR: usize = 0x3028;
const DONE: u32 = 1 << 0;
const NOT_ACKNOWLEDGED: u32 = 1 << 2;
const EDID_ADDRESS: u32 = 0x50;
const SCDC_ADDRESS: u32 = 0x54;

/// Why a DDC read failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DdcError {
    TimedOut,
    NoSink,
}

/// What link training asks of the PHY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrlRequest {
    /// Feed-forward equalisation at `level` (0 to 3), pre-shoot and de-emphasis as `mode`'s
    /// bits 0 and 1 say.
    Equalisation { level: u8, mode: u8 },
    /// The PHY brought up again on a slower link.
    Link(FrlLink),
}

/// Why FRL link training failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrlError {
    /// An SCDC transfer failed.
    Ddc(DdcError),
    /// The sink has no SCDC version, or never said it was ready to train.
    NotReady,
    /// The sink asked for more equalisation than the PHY has.
    EqualisationExhausted,
    /// The sink asked for a slower link than carries the picture.
    TooSlow,
    /// The PHY did not come up on the slower link.
    Phy,
    /// The sink neither finished training nor said to start in time.
    TimedOut,
}

impl From<DdcError> for FrlError {
    fn from(error: DdcError) -> Self {
        Self::Ddc(error)
    }
}

/// Carries out a training request on the PHY, given the training's own `keep_waiting` and
/// `pause`: whether the PHY took it.
pub type PhyRequests<'a> =
    dyn FnMut(FrlRequest, &mut dyn FnMut() -> bool, &mut dyn FnMut(u32)) -> bool + 'a;

fn little_endian_word(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .rev()
        .fold(0, |word, &byte| word << 8 | u32::from(byte))
}

enum TrainingStep {
    OutOfEqualisation,
    Slower,
    Done,
}

/// One transmitter, through its registers in `regs`.
#[derive(Debug)]
pub struct DwHdmiQp<R: RegisterIo> {
    regs: R,
}

impl<R: RegisterIo> DwHdmiQp<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    fn modify(&self, register: usize, mask: u32, value: u32) {
        let kept = self.regs.read32(register) & !mask;
        self.regs.write32(register, kept | value & mask);
    }

    /// Readies the transmitter: interrupts masked, its timer base set, the DDC master reset at
    /// standard speed.
    pub fn initialize(&self) {
        self.regs.write32(MAIN_0_MASK, 0);
        self.regs.write32(MAIN_1_MASK, 0);
        self.regs.write32(TIMER_BASE, TIMER_AT_428_MHZ);
        self.regs.write32(DDC_CONTROL, DDC_RESET);
        self.regs.write32(DDC_SCL, DDC_SCL_STANDARD);
        self.modify(DDC_INTERFACE, FAST_MODE, 0);
        self.regs.write32(MAIN_1_CLEAR, DONE | NOT_ACKNOWLEDGED);
    }

    fn ddc_operation(
        &self,
        target: u32,
        offset: u32,
        operation: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), DdcError> {
        let interrupts = DONE | NOT_ACKNOWLEDGED;
        self.modify(DDC_INTERFACE, TARGET_MASK, target << TARGET_SHIFT);
        self.modify(
            DDC_INTERFACE,
            BYTE_ADDRESS_MASK,
            (offset & 0xff) << BYTE_ADDRESS_SHIFT,
        );
        self.modify(DDC_INTERFACE, OPERATION_MASK, operation);
        let status = loop {
            let status = self.regs.read32(MAIN_1_STATUS) & interrupts;
            if status != 0 {
                self.regs.write32(MAIN_1_CLEAR, status);
                break Some(status);
            }
            if !keep_waiting() {
                break None;
            }
            core::hint::spin_loop();
        };
        self.modify(DDC_INTERFACE, OPERATION_MASK, 0);
        let result = match status {
            None => Err(DdcError::TimedOut),
            Some(status) if status & NOT_ACKNOWLEDGED != 0 => Err(DdcError::NoSink),
            Some(_) => Ok(()),
        };
        if result.is_err() {
            self.regs.write32(DDC_CONTROL, DDC_RESET);
        }
        result
    }

    fn with_ddc_interrupts<T>(&self, transfer: impl FnOnce() -> T) -> T {
        let interrupts = DONE | NOT_ACKNOWLEDGED;
        self.modify(MAIN_1_MASK, interrupts, interrupts);
        let result = transfer();
        self.modify(MAIN_1_MASK, interrupts, 0);
        result
    }

    /// Reads EDID block `block` (0 or 1) into `out` over the DDC.
    pub fn read_edid(
        &self,
        block: u8,
        out: &mut [u8; crate::edid::BLOCK_BYTES],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), DdcError> {
        let first = u32::from(block) * crate::edid::BLOCK_BYTES as u32;
        self.with_ddc_interrupts(|| {
            for (index, byte) in out.iter_mut().enumerate() {
                let offset = first + index as u32;
                self.ddc_operation(EDID_ADDRESS, offset, READ, keep_waiting)?;
                *byte = self.regs.read32(DDC_READ_DATA) as u8;
            }
            Ok(())
        })
    }

    /// Writes `value` to the sink's SCDC register `register` over the DDC.
    pub fn write_scdc(
        &self,
        register: u8,
        value: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), DdcError> {
        self.regs.write32(DDC_WRITE_DATA, u32::from(value));
        self.with_ddc_interrupts(|| {
            self.ddc_operation(SCDC_ADDRESS, u32::from(register), WRITE, keep_waiting)
        })
    }

    /// Reads the sink's SCDC register `register` over the DDC.
    pub fn read_scdc(
        &self,
        register: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<u8, DdcError> {
        self.with_ddc_interrupts(|| {
            self.ddc_operation(SCDC_ADDRESS, u32::from(register), READ, keep_waiting)?;
            Ok(self.regs.read32(DDC_READ_DATA) as u8)
        })
    }

    /// Switches the transmitter's HDMI 2.0 scrambler on or off.
    pub fn set_scrambling(&self, on: bool) {
        let value = match on {
            true => SCRAMBLER_ON,
            false => 0,
        };
        self.regs.write32(SCRAMBLER, value);
    }

    /// Switches the link to HDMI mode with HDCP 2 bypassed, as a scrambled link at HDMI 2.0
    /// rates needs.
    pub fn enable_hdmi(&self) {
        self.modify(HDCP2_LOGIC, HDCP2_BYPASS, HDCP2_BYPASS);
        self.modify(LINK, DVI, 0);
    }

    /// Switches the link to DVI: no infoframes, no audio, HDCP 2 bypassed.
    pub fn enable_dvi(&self) {
        self.modify(HDCP2_LOGIC, HDCP2_BYPASS, HDCP2_BYPASS);
        self.modify(LINK, DVI, DVI);
    }

    /// Sends the AVI InfoFrame `frame` (header, checksum, payload) with every picture.
    pub fn send_avi(&self, frame: &[u8]) {
        let Some((&[_, version, length], body)) = frame.split_first_chunk::<3>() else {
            return;
        };
        self.regs.write32(
            AVI_PACKET,
            u32::from(version) << 8 | u32::from(length) << 16,
        );
        for (index, word) in body.chunks(4).enumerate() {
            self.regs
                .write32(AVI_PACKET + 4 + index * 4, little_endian_word(word));
        }
        self.modify(PACKET_RATE, AVI_EVERY_SECOND_FIELD, 0);
        self.modify(PACKETS_ENABLED, AVI_PACKETS, AVI_PACKETS);
    }

    /// Announces the picture `timing` compressed as `picture`, before the link starts.
    pub fn announce_compression(&self, picture: &CompressedPicture, timing: &crate::edid::Timing) {
        self.stop_announcing_compression();
        let back_porch =
            timing.horizontal_blank - timing.horizontal_sync_offset - timing.horizontal_sync_width;
        let parameters = picture.dsc.pps();
        let blanking = [
            timing.horizontal_sync_offset,
            timing.horizontal_sync_width,
            back_porch,
            picture.line_bytes(),
        ];
        let mut data = [0u8; COMPRESSION_PARTS * PART_WORDS * 4];
        data[0] = NEW_SYNCHRONOUS_VIDEO_DATA;
        data[COMPRESSION_HEADER_BYTES - 1] = COMPRESSION_DATA_BYTES;
        let after_parameters = COMPRESSION_HEADER_BYTES + parameters.len();
        data[COMPRESSION_HEADER_BYTES..after_parameters].copy_from_slice(&parameters);
        for (value, bytes) in blanking
            .iter()
            .zip(data[after_parameters..].chunks_exact_mut(2))
        {
            bytes.copy_from_slice(&(*value as u16).to_le_bytes());
        }
        for (part, words) in data.chunks_exact(PART_WORDS * 4).enumerate() {
            let place = match part {
                0 => PART_FIRST,
                part if part == COMPRESSION_PARTS - 1 => PART_LAST,
                _ => 0,
            };
            let packet = COMPRESSION_PACKET + part * PART_STRIDE;
            self.regs.write32(packet, (part as u32) << 16 | place << 8);
            for (index, word) in words.chunks_exact(4).enumerate() {
                self.regs
                    .write32(packet + 4 + index * 4, little_endian_word(word));
            }
        }
        self.modify(PACKETS_ENABLED, COMPRESSION_PACKETS, COMPRESSION_PACKETS);
    }

    /// Stops announcing a compressed picture.
    pub fn stop_announcing_compression(&self) {
        self.modify(PACKETS_ENABLED, COMPRESSION_PACKETS, 0);
    }

    /// Tells the sink to blank its picture until the link is trained again.
    pub fn mute_picture(&self) {
        self.regs.write32(PACKET_CONTROL, PICTURE_MUTED);
        self.modify(
            PACKETS_ENABLED,
            GENERAL_CONTROL_PACKETS,
            GENERAL_CONTROL_PACKETS,
        );
    }

    /// Switches the link to FRL on `link`'s three or four lanes, video held back until training
    /// ends.
    pub fn start_frl(&self, link: FrlLink) {
        let lanes = match link.lanes {
            4 => FRL_FOUR_LANES,
            _ => 0,
        };
        self.modify(LINK, FRL | FRL_FOUR_LANES, FRL | lanes);
    }

    /// Switches the link back to TMDS, video flowing.
    pub fn stop_frl(&self) {
        self.modify(GLOBAL_DISABLE, VIDEO_DATAPATH_DISABLED, 0);
        self.modify(LINK, FRL | FRL_FOUR_LANES, 0);
    }

    /// Trains the FRL link `link` that [`Self::start_frl`] switched on with the sink over SCDC,
    /// at most up to equalisation level `most_ffe` and down to the link `slowest`: the link it
    /// settled on, video flowing. `phy` carries out the sink's requests and says whether the
    /// PHY took them; `pause` waits the microseconds it is given.
    pub fn train_frl(
        &self,
        link: FrlLink,
        slowest: FrlLink,
        most_ffe: u8,
        phy: &mut PhyRequests<'_>,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<FrlLink, FrlError> {
        let result = self.run_training(
            link,
            slowest,
            most_ffe.min(MOST_FFE_LEVEL),
            phy,
            keep_waiting,
            pause,
        );
        if result.is_err() {
            let _ = self.write_scdc(SCDC_CONFIG_1, 0, &mut *keep_waiting);
            let _ = self.write_scdc(SCDC_UPDATE, FLT_UPDATE, &mut *keep_waiting);
        }
        result
    }

    fn run_training(
        &self,
        mut link: FrlLink,
        slowest: FrlLink,
        most_ffe: u8,
        phy: &mut PhyRequests<'_>,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<FrlLink, FrlError> {
        self.modify(
            GLOBAL_DISABLE,
            VIDEO_DATAPATH_DISABLED,
            VIDEO_DATAPATH_DISABLED,
        );
        self.regs
            .write32(GLOBAL_RESET_REQUEST, VIDEO_DATAPATH_RESET);
        if self.read_scdc(SCDC_SINK_VERSION, &mut *keep_waiting)? == 0 {
            return Err(FrlError::NotReady);
        }
        self.write_scdc(SCDC_SOURCE_VERSION, 1, &mut *keep_waiting)?;
        let mut no_timeout =
            self.read_scdc(SCDC_SOURCE_TEST, &mut *keep_waiting)? & NO_TIMEOUT != 0;
        let mut ready = false;
        for _ in 0..READY_POLLS {
            if self.read_scdc(SCDC_STATUS_0, &mut *keep_waiting)? & FLT_READY != 0 {
                ready = true;
                break;
            }
            pause(READY_POLL_MICROSECONDS);
        }
        if !ready {
            return Err(FrlError::NotReady);
        }
        let configuration = most_ffe << FFE_LEVELS_SHIFT | link.code();
        self.write_scdc(SCDC_CONFIG_1, configuration, &mut *keep_waiting)?;
        self.write_scdc(SCDC_CONFIG_0, 0, &mut *keep_waiting)?;
        loop {
            let mut ffe = 0;
            let step = self.train_lanes(
                &mut ffe,
                most_ffe,
                &mut no_timeout,
                phy,
                keep_waiting,
                pause,
            )?;
            match step {
                TrainingStep::Done => {}
                TrainingStep::OutOfEqualisation => return Err(FrlError::EqualisationExhausted),
                TrainingStep::Slower => {
                    link = link
                        .slower()
                        .filter(|slower| slower.rate() >= slowest.rate())
                        .ok_or(FrlError::TooSlow)?;
                    if !phy(FrlRequest::Link(link), &mut *keep_waiting, &mut *pause) {
                        return Err(FrlError::Phy);
                    }
                    self.start_frl(link);
                    let configuration = most_ffe << FFE_LEVELS_SHIFT | link.code();
                    self.write_scdc(SCDC_CONFIG_1, configuration, &mut *keep_waiting)?;
                    self.write_scdc(SCDC_UPDATE, FLT_UPDATE, &mut *keep_waiting)?;
                    continue;
                }
            }
            match self.wait_for_start(keep_waiting, pause)? {
                true => return Ok(link),
                false => continue,
            }
        }
    }

    fn train_lanes(
        &self,
        ffe: &mut u8,
        most_ffe: u8,
        no_timeout: &mut bool,
        phy: &mut PhyRequests<'_>,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<TrainingStep, FrlError> {
        let mut polls = 0;
        while polls < TRAINING_POLLS || *no_timeout {
            polls += 1;
            if !keep_waiting() {
                return Err(FrlError::TimedOut);
            }
            pause(TRAINING_POLL_MICROSECONDS);
            let update = self.read_scdc(SCDC_UPDATE, &mut *keep_waiting)?;
            if update & SOURCE_TEST_UPDATE != 0 {
                let test = self.read_scdc(SCDC_SOURCE_TEST, &mut *keep_waiting)?;
                *no_timeout = test & NO_TIMEOUT != 0;
                let mode = match (test >> FFE_MODE_SHIFT) & ALL_FFE {
                    0 => ALL_FFE,
                    mode => mode,
                };
                phy(
                    FrlRequest::Equalisation { level: *ffe, mode },
                    &mut *keep_waiting,
                    &mut *pause,
                );
            }
            if update & (FLT_START | FLT_UPDATE) == 0 {
                if update & SOURCE_TEST_UPDATE != 0 {
                    self.write_scdc(SCDC_UPDATE, update, &mut *keep_waiting)?;
                }
                continue;
            }
            if update & FLT_UPDATE == 0 {
                continue;
            }
            let low = self.read_scdc(SCDC_LANES_0_1, &mut *keep_waiting)?;
            let high = self.read_scdc(SCDC_LANES_2_3, &mut *keep_waiting)?;
            let lanes = [low & 0xf, low >> 4, high & 0xf, high >> 4];
            let step = if lanes.iter().all(|&lane| lane == LANE_DONE) {
                self.regs.write32(TRAINING_PATTERNS, 0);
                Some(TrainingStep::Done)
            } else if lanes.contains(&LANE_SLOWER_RATE) {
                Some(TrainingStep::Slower)
            } else if lanes.contains(&LANE_FASTER_FFE) {
                match *ffe < most_ffe {
                    true => {
                        *ffe += 1;
                        let request = FrlRequest::Equalisation {
                            level: *ffe,
                            mode: ALL_FFE,
                        };
                        phy(request, &mut *keep_waiting, &mut *pause);
                        None
                    }
                    false => Some(TrainingStep::OutOfEqualisation),
                }
            } else {
                let patterns = lanes
                    .iter()
                    .enumerate()
                    .fold(PATTERNS_IN_LANE_ORDER, |patterns, (lane, &pattern)| {
                        patterns | u32::from(pattern) << (4 * (lane + 1))
                    });
                self.regs.write32(TRAINING_PATTERNS, patterns);
                None
            };
            self.write_scdc(SCDC_UPDATE, update, &mut *keep_waiting)?;
            if let Some(step) = step {
                return Ok(step);
            }
        }
        Err(FrlError::TimedOut)
    }

    fn wait_for_start(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<bool, FrlError> {
        for _ in 0..TRAINING_POLLS {
            if !keep_waiting() {
                return Err(FrlError::TimedOut);
            }
            pause(TRAINING_POLL_MICROSECONDS);
            let update = self.read_scdc(SCDC_UPDATE, &mut *keep_waiting)?;
            if update & FLT_START != 0 {
                self.modify(GLOBAL_DISABLE, VIDEO_DATAPATH_DISABLED, 0);
                self.write_scdc(SCDC_UPDATE, FLT_START, &mut *keep_waiting)?;
                self.regs.write32(PACKET_CONTROL, PACKETS_AFTER_TRAINING);
                self.modify(
                    PACKETS_ENABLED,
                    GENERAL_CONTROL_PACKETS,
                    GENERAL_CONTROL_PACKETS,
                );
                return Ok(true);
            }
            if update & FLT_UPDATE != 0 {
                self.write_scdc(SCDC_UPDATE, FLT_UPDATE, &mut *keep_waiting)?;
                return Ok(false);
            }
        }
        Err(FrlError::TimedOut)
    }

    /// Whether the sink of a trained FRL link asks for it to be trained again (its
    /// `FLT_update` flag), which it may at any time; the source looks at least every 250 ms.
    pub fn frl_update_requested(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<bool, DdcError> {
        Ok(self.read_scdc(SCDC_UPDATE, keep_waiting)? & FLT_UPDATE != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn each_edid_byte_is_addressed_read_and_acknowledged() {
        let regs = FakeRegs::default();
        regs.script_reads(MAIN_1_STATUS, &[DONE; 128]);
        let bytes: Vec<u32> = (0..128).collect();
        regs.script_reads(DDC_READ_DATA, &bytes);
        let hdmi = DwHdmiQp::new(regs);
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        hdmi.read_edid(0, &mut block, &mut || false).unwrap();
        assert_eq!(block[127], 127);
        let writes = hdmi.regs.writes();
        assert!(writes.contains(&(DDC_INTERFACE, 0x50 << 5)));
        assert!(writes.contains(&(DDC_INTERFACE, 127 << 12)));
        assert!(writes.contains(&(DDC_INTERFACE, READ)));
        assert!(writes.contains(&(MAIN_1_CLEAR, DONE)));
    }

    #[test]
    fn an_scdc_write_puts_the_byte_first_then_starts_a_write_at_0x54() {
        let regs = FakeRegs::default();
        regs.script_reads(MAIN_1_STATUS, &[DONE]);
        let hdmi = DwHdmiQp::new(regs);
        hdmi.write_scdc(0x20, 0x03, &mut || false).unwrap();
        let writes = hdmi.regs.writes();
        assert_eq!(writes[0], (DDC_WRITE_DATA, 0x03));
        assert!(writes.contains(&(DDC_INTERFACE, 0x54 << 5)));
        assert!(writes.contains(&(DDC_INTERFACE, 0x20 << 12)));
        assert!(writes.contains(&(DDC_INTERFACE, WRITE)));
        hdmi.set_scrambling(true);
        assert_eq!(hdmi.regs.writes().last(), Some(&(SCRAMBLER, SCRAMBLER_ON)));
    }

    #[test]
    fn frl_training_sends_the_asked_patterns_then_starts_video() {
        let regs = FakeRegs::default();
        regs.script_reads(MAIN_1_STATUS, &[DONE; 64]);
        let answers = [
            1, 0, FLT_READY, FLT_UPDATE, 0x21, 0x43, FLT_UPDATE, 0, 0, FLT_START,
        ];
        let answers: Vec<u32> = answers.iter().map(|&byte| u32::from(byte)).collect();
        regs.script_reads(DDC_READ_DATA, &answers);
        let hdmi = DwHdmiQp::new(regs);
        let link = FrlLink {
            lanes: 4,
            gigabits: 10,
        };
        hdmi.start_frl(link);
        let mut requests = Vec::new();
        let trained = hdmi.train_frl(
            link,
            link,
            3,
            &mut |request, _, _| {
                requests.push(request);
                true
            },
            &mut || true,
            &mut |_| {},
        );
        assert_eq!(trained, Ok(link));
        assert!(requests.is_empty());
        let writes = hdmi.regs.writes();
        assert!(writes.contains(&(TRAINING_PATTERNS, 0x4_321f)));
        assert!(writes.contains(&(TRAINING_PATTERNS, 0)));
        assert!(writes.contains(&(DDC_WRITE_DATA, 0x35)));
        assert!(writes.contains(&(PACKET_CONTROL, PACKETS_AFTER_TRAINING)));
        assert!(writes.contains(&(LINK, FRL | FRL_FOUR_LANES)));
    }

    #[test]
    fn frl_training_ends_when_its_time_is_up() {
        let regs = FakeRegs::default();
        regs.script_reads(MAIN_1_STATUS, &[DONE; 64]);
        let answers = [1, u32::from(NO_TIMEOUT), u32::from(FLT_READY)];
        regs.script_reads(DDC_READ_DATA, &answers);
        let hdmi = DwHdmiQp::new(regs);
        let link = FrlLink {
            lanes: 4,
            gigabits: 10,
        };
        let mut looks = 3;
        let trained = hdmi.train_frl(
            link,
            link,
            0,
            &mut |_, _, _| true,
            &mut || {
                looks -= 1;
                looks > 0
            },
            &mut |_| {},
        );
        assert_eq!(trained, Err(FrlError::TimedOut));
    }

    #[test]
    fn a_compressed_picture_is_announced_in_six_parts() {
        use super::super::hdmi_dsc::compressed_picture;
        use super::super::hdmi_sink::{HdmiSink, avi_infoframe, vic_timing};
        let timing = vic_timing(199).unwrap();
        let sink = HdmiSink {
            dsc_1p2: true,
            dsc_max_frl: 5,
            dsc_max_slices: 7,
            dsc_chunk_kilobytes: 11,
            ..HdmiSink::default()
        };
        let picture = compressed_picture(&sink, &timing, &[4, 8]).unwrap();
        let hdmi = DwHdmiQp::new(FakeRegs::default());
        hdmi.announce_compression(&picture, &timing);
        let pps = picture.dsc.pps();
        let writes = hdmi.regs.writes();
        assert!(writes.contains(&(0xd20, 0x8000)));
        assert!(writes.contains(&(0xd24, 0x86)));
        assert!(writes.contains(&(0xd28, 136 << 16 | u32::from(pps[0]) << 24)));
        assert!(writes.contains(&(0xd40, 1 << 16)));
        let tail = u32::from_le_bytes([pps[125], pps[126], pps[127], 0x28]);
        assert!(writes.contains(&(0xdb8, tail)));
        assert!(writes.contains(&(0xdbc, 0x5000_b002)));
        assert!(writes.contains(&(0xdc0, 5 << 16 | 0x4000)));
        assert!(writes.contains(&(0xdc4, 11_520 << 8 | 0x02)));
        assert!(writes.contains(&(PACKETS_ENABLED, COMPRESSION_PACKETS)));
        hdmi.send_avi(&avi_infoframe(199));
        let writes = hdmi.regs.writes();
        assert!(writes.contains(&(AVI_PACKET, 3 << 8 | 13 << 16)));
        assert_eq!(writes.iter().filter(|(at, _)| *at == 0xbe8).count(), 1);
    }

    #[test]
    fn a_refused_byte_stops_the_read() {
        let regs = FakeRegs::default();
        regs.script_reads(MAIN_1_STATUS, &[NOT_ACKNOWLEDGED]);
        let hdmi = DwHdmiQp::new(regs);
        let mut block = [0u8; crate::edid::BLOCK_BYTES];
        assert_eq!(
            hdmi.read_edid(1, &mut block, &mut || false),
            Err(DdcError::NoSink)
        );
        assert!(hdmi.regs.writes().contains(&(DDC_CONTROL, DDC_RESET)));
    }
}
