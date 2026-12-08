//! The Analogix DisplayPort transmitter as Rockchip's RK3399 eDP (#222): reset into a known
//! state with its analog block set for the 24 MHz reference, powered up, then its AUX channel
//! for the panel's DPCD and EDID (one transaction of up to 16 bytes through its buffer at a
//! time), the link at RBR or HBR on up to four lanes trained through the shared
//! [`display_port::train`], and the VOP's pixels taken in as a slave stream whose M/N the
//! transmitter measures itself.

use crate::display_port::{self, Drive, Link};
use crate::io::RegisterIo;

/// The device tree `compatible` string of the RK3399's eDP transmitter.
pub const RK3399_COMPATIBLE: &[u8] = b"rockchip,rk3399-edp";

/// The link rates the transmitter reaches, as DPCD link rate codes (RBR and HBR).
pub const RATE_CODES: [u8; 2] = [0x06, 0x0a];

const SOFTWARE_RESET: usize = 0x14;
const FUNCTIONS_1: usize = 0x18;
const FUNCTIONS_2: usize = 0x1c;
const VIDEO_CONTROL_1: usize = 0x20;
const VIDEO_CONTROL_2: usize = 0x24;
const VIDEO_CONTROL_3: usize = 0x28;
const VIDEO_CONTROL_8: usize = 0x3c;
const VIDEO_CONTROL_10: usize = 0x44;
const PLL_1: usize = 0xfc;
const POWER_DOWN: usize = 0x12c;
const LANE_MAP: usize = 0x35c;
const ANALOG_1: usize = 0x370;
const ANALOG_2: usize = 0x374;
const ANALOG_3: usize = 0x378;
const PLL_FILTER: usize = 0x37c;
const AMPLITUDE: usize = 0x380;
const AUX_RETRY: usize = 0x390;
const COMMON_STATUS_1: usize = 0x3c4;
const COMMON_STATUS_2: usize = 0x3c8;
const COMMON_STATUS_3: usize = 0x3cc;
const COMMON_STATUS_4: usize = 0x3d0;
const STATUS: usize = 0x3dc;
const COMMON_MASKS: [usize; 4] = [0x3e0, 0x3e4, 0x3e8, 0x3ec];
const STATUS_MASK: usize = 0x3f8;
const INTERRUPT_CONTROL: usize = 0x3fc;
const SYSTEM_1: usize = 0x600;
const SYSTEM_2: usize = 0x604;
const SYSTEM_3: usize = 0x608;
const SYSTEM_4: usize = 0x60c;
const PACKET_SEND: usize = 0x640;
const HDCP: usize = 0x648;
const LINK_RATE: usize = 0x680;
const LANE_COUNT: usize = 0x684;
const TRAINING_PATTERN: usize = 0x688;
const LANE_TRAINING: usize = 0x68c;
const DEBUG: usize = 0x6c0;
const HPD_DEGLITCH_LOW: usize = 0x6c4;
const HPD_DEGLITCH_HIGH: usize = 0x6c8;
const LINK_DEBUG: usize = 0x6e0;
const N_VIDEO: [usize; 3] = [0x70c, 0x710, 0x714];
const PHY_TEST: usize = 0x724;
const VIDEO_FIFO_THRESHOLD: usize = 0x730;
const AUDIO_MARGIN: usize = 0x73c;
const M_VIDEO_FILTER: usize = 0x764;
const M_AUDIO_FILTER: usize = 0x778;
const AUX_DEFER: usize = 0x788;
const BUFFER_CONTROL: usize = 0x790;
const AUX_CONTROL_1: usize = 0x794;
const AUX_ADDRESS: [usize; 3] = [0x798, 0x79c, 0x7a0];
const AUX_CONTROL_2: usize = 0x7a4;
const BUFFER: usize = 0x7c0;
const GENERAL: usize = 0x800;

const RESET_TRANSMITTER: u32 = 1 << 0;
const VIDEO_CAPTURE_OFF: u32 = 1 << 6;
const VIDEO_FIFO_OFF: u32 = 1 << 5;
const SOFTWARE_OFF: u32 = 1 << 0;
const SSC_OFF: u32 = 1 << 7;
const AUX_OFF: u32 = 1 << 2;
const SERDES_FIFO_OFF: u32 = 1 << 1;
const LINK_CLOCK_DOMAIN_OFF: u32 = 1 << 0;
const VIDEO_ENABLED: u32 = 1 << 7;
const VIDEO_MUTED: u32 = 1 << 6;
const IDENTITY_LANES: u32 = 3 << 6 | 2 << 4 | 1 << 2;
const ALL_POWERED_DOWN: u32 = 0xff;
const BANDGAP: u32 = 1 << 7;
const PLL_POWERED_DOWN: u32 = 1 << 4;
const PLL_LOCK_CHANGED: u32 = 1 << 6;
const PLL_LOCK_FORCED: u32 = 1 << 3;
const PLL_LOCK_CONTROL: u32 = 1 << 2;
const PLL_LOCKED: u32 = 1 << 4;
const PLUGGED: u32 = 1 << 0;
const HPD_FORCED: u32 = 1 << 5;
const HPD_CONTROL: u32 = 1 << 4;
const REPLY_RECEIVED: u32 = 1 << 1;
const AUX_ERROR: u32 = 1 << 0;
const DEFER_ENABLED: u32 = 1 << 7;
const BUFFER_CLEAR: u32 = 1 << 7;
const AUX_NATIVE: u32 = 1 << 3;
const AUX_READ: u32 = 1 << 0;
const AUX_RUN: u32 = 1 << 0;
const SCRAMBLING_OFF: u32 = 1 << 5;
const MACRO_RESET: u32 = 1 << 5;
const VIDEO_CHANGES: u32 = 1 << 7 | 1 << 3 | 1 << 1;
const CHANGE_CRITERIA_4: u32 = 4 << 4 | 1 << 0;
const RESOLUTION_THRESHOLDS: u32 = 2 << 4;
const EIGHT_BITS_A_COMPONENT: u32 = 1 << 4;
const YCC_COEFFICIENT: u32 = 1 << 7;
const STREAM_CLOCK_DETECTED: u32 = 1 << 2;
const STREAM_CLOCK_CHANGED: u32 = 1 << 2;
const FIXED_M: u32 = 1 << 2;
const TIMING_FROM_REGISTERS: u32 = 1 << 4;
const INTERLACED: u32 = 1 << 2;
const VSYNC_LOW: u32 = 1 << 1;
const HSYNC_LOW: u32 = 1 << 0;
const VIDEO_MODE_MASK: u32 = 1 << 0;
const SLAVE_VIDEO_SPDIF_AUDIO: u32 = 1 << 8 | 1 << 0;
const STREAM_VALID: u32 = 1 << 2;
const AUX_CHUNK: usize = 16;
const EDID_ADDRESS: u32 = 0x50;
const STREAM_CHECKS: u32 = 100;

/// Why an AUX transaction failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuxError {
    TimedOut,
    Refused,
    Invalid,
}

/// One transmitter, through its registers in `regs`.
#[derive(Debug)]
pub struct AnalogixDp<R: RegisterIo> {
    regs: R,
}

fn wait(
    regs: &dyn RegisterIo,
    register: usize,
    ready: &dyn Fn(u32) -> bool,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    loop {
        if ready(regs.read32(register)) {
            return true;
        }
        if !keep_waiting() {
            return false;
        }
        core::hint::spin_loop();
    }
}

impl<R: RegisterIo> AnalogixDp<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    fn modify(&self, register: usize, clear: u32, set: u32) {
        let value = self.regs.read32(register) & !clear | set;
        self.regs.write32(register, value);
    }

    fn reset_aux(&self, pause: &mut dyn FnMut(u32)) {
        self.modify(FUNCTIONS_2, 0, AUX_OFF);
        self.regs
            .write32(STATUS, REPLY_RECEIVED | AUX_ERROR);
        self.modify(POWER_DOWN, 0, 1 << 5);
        pause(10);
        self.modify(POWER_DOWN, 1 << 5, 0);
        self.modify(FUNCTIONS_2, 0, AUX_OFF);
        self.regs.write32(AUX_RETRY, 0);
        self.regs.write32(AUX_DEFER, DEFER_ENABLED | 1);
        self.modify(FUNCTIONS_2, AUX_OFF, 0);
    }

    /// Resets the transmitter, sets its analog block for the RK3399's 24 MHz reference and
    /// readies its AUX channel; `force_hpd` holds hot-plug asserted for panels that do not
    /// drive it. `pause` waits the microseconds it is given.
    pub fn initialize(&self, force_hpd: bool, pause: &mut dyn FnMut(u32)) {
        self.modify(VIDEO_CONTROL_1, VIDEO_ENABLED | VIDEO_MUTED, 0);
        self.regs.write32(
            FUNCTIONS_1,
            VIDEO_CAPTURE_OFF | VIDEO_FIFO_OFF | SOFTWARE_OFF,
        );
        self.regs.write32(
            FUNCTIONS_2,
            SSC_OFF | AUX_OFF | SERDES_FIFO_OFF | LINK_CLOCK_DOMAIN_OFF,
        );
        pause(20);
        self.regs.write32(LANE_MAP, IDENTITY_LANES);
        let defaults = [
            (SYSTEM_1, 0x00),
            (SYSTEM_2, 0x40),
            (SYSTEM_3, 0x00),
            (SYSTEM_4, 0x00),
            (PACKET_SEND, 0x00),
            (HDCP, 0x00),
            (HPD_DEGLITCH_LOW, 0x5e),
            (HPD_DEGLITCH_HIGH, 0x1a),
            (LINK_DEBUG, 0x10),
            (PHY_TEST, 0x00),
            (VIDEO_FIFO_THRESHOLD, 0x00),
            (AUDIO_MARGIN, 0x20),
            (M_VIDEO_FILTER, 0x04),
            (M_AUDIO_FILTER, 0x02),
            (GENERAL, 0x0101),
            (SOFTWARE_RESET, RESET_TRANSMITTER),
            (ANALOG_1, 1 << 4),
            (ANALOG_2, 1 << 3 | 0x4),
            (PLL_1, 1 << 0),
            (0x9e4, 0x95),
            (0x9e8, 0x40),
            (0x9ec, 0x58),
            (0xa00, 0x22),
            (ANALOG_3, 0x4 << 5 | 0x5),
            (PLL_FILTER, 1 << 6 | 2 << 4 | 1 << 2 | 0x3),
            (AMPLITUDE, 0),
            (INTERRUPT_CONTROL, 1 << 1 | 1 << 0),
            (COMMON_STATUS_1, 0xff),
            (COMMON_STATUS_2, 0x4f),
            (COMMON_STATUS_3, 0xe0),
            (COMMON_STATUS_4, 0xe7),
            (STATUS, 0x63),
        ];
        for (register, value) in defaults {
            self.regs.write32(register, value);
        }
        for mask in COMMON_MASKS {
            self.regs.write32(mask, 0);
        }
        self.regs.write32(STATUS_MASK, 0);
        self.modify(FUNCTIONS_1, SOFTWARE_OFF, 0);
        self.regs.write32(COMMON_STATUS_4, 1 << 2 | 1 << 1 | PLUGGED);
        self.regs.write32(STATUS, 1 << 6);
        let hpd = match force_hpd {
            true => HPD_FORCED | HPD_CONTROL,
            false => 0,
        };
        self.modify(SYSTEM_3, HPD_FORCED | HPD_CONTROL, hpd);
        self.reset_aux(pause);
    }

    /// Powers the analog block and PLL up and starts the link clock domains.
    pub fn power_up(&self, pause: &mut dyn FnMut(u32)) {
        self.regs.write32(POWER_DOWN, ALL_POWERED_DOWN);
        pause(10);
        self.regs
            .write32(POWER_DOWN, ALL_POWERED_DOWN & !BANDGAP);
        pause(10);
        self.regs.write32(POWER_DOWN, 0);
        self.regs.write32(COMMON_STATUS_1, PLL_LOCK_CHANGED);
        self.modify(DEBUG, PLL_LOCK_FORCED | PLL_LOCK_CONTROL, 0);
        self.modify(POWER_DOWN, PLL_POWERED_DOWN, 0);
        self.modify(
            FUNCTIONS_2,
            SERDES_FIFO_OFF | LINK_CLOCK_DOMAIN_OFF | AUX_OFF,
            0,
        );
    }

    /// Whether a panel or screen is plugged in, or hot-plug is forced.
    pub fn plugged(&self) -> bool {
        let forced = self.regs.read32(SYSTEM_3) & (HPD_FORCED | HPD_CONTROL) != 0;
        forced || self.regs.read32(COMMON_STATUS_4) & PLUGGED != 0
    }

    fn transaction(
        &self,
        command: u32,
        address: u32,
        bytes: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), AuxError> {
        if bytes.is_empty() || bytes.len() > AUX_CHUNK {
            return Err(AuxError::Invalid);
        }
        self.regs.write32(BUFFER_CONTROL, BUFFER_CLEAR);
        let length = (bytes.len() as u32 - 1) << 4;
        self.regs.write32(AUX_CONTROL_1, command | length);
        for (index, register) in AUX_ADDRESS.into_iter().enumerate() {
            let mask = match index {
                2 => 0x0f,
                _ => 0xff,
            };
            self.regs
                .write32(register, address >> (8 * index) & mask);
        }
        let read = command & AUX_READ != 0;
        if !read {
            for (index, &byte) in bytes.iter().enumerate() {
                self.regs.write32(BUFFER + 4 * index, u32::from(byte));
            }
        }
        self.regs.write32(AUX_CONTROL_2, AUX_RUN);
        let finished = wait(
            &self.regs,
            AUX_CONTROL_2,
            &|value| value & AUX_RUN == 0,
            keep_waiting,
        ) && wait(
            &self.regs,
            STATUS,
            &|value| value & REPLY_RECEIVED != 0,
            keep_waiting,
        );
        if !finished {
            self.reset_aux(pause);
            return Err(AuxError::TimedOut);
        }
        self.regs.write32(STATUS, REPLY_RECEIVED);
        if self.regs.read32(STATUS) & AUX_ERROR != 0 {
            self.regs.write32(STATUS, AUX_ERROR);
            self.reset_aux(pause);
            return Err(AuxError::Refused);
        }
        if read {
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = self.regs.read32(BUFFER + 4 * index) as u8;
            }
        }
        Ok(())
    }

    /// Reads the sink's DPCD from `address` into `out`, sixteen bytes at a time.
    pub fn read_dpcd(
        &self,
        address: u32,
        out: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), AuxError> {
        for (index, chunk) in out.chunks_mut(AUX_CHUNK).enumerate() {
            let at = address + (index * AUX_CHUNK) as u32;
            self.transaction(AUX_NATIVE | AUX_READ, at, chunk, keep_waiting, pause)?;
        }
        Ok(())
    }

    /// Writes `bytes` to the sink's DPCD at `address`, sixteen bytes at a time.
    pub fn write_dpcd(
        &self,
        address: u32,
        bytes: &[u8],
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), AuxError> {
        let mut chunk = [0u8; AUX_CHUNK];
        for (index, part) in bytes.chunks(AUX_CHUNK).enumerate() {
            chunk[..part.len()].copy_from_slice(part);
            let at = address + (index * AUX_CHUNK) as u32;
            self.transaction(AUX_NATIVE, at, &mut chunk[..part.len()], keep_waiting, pause)?;
        }
        Ok(())
    }

    /// Reads EDID block `block` (0 or 1) into `out` over I2C-over-AUX: the offset written,
    /// then sixteen bytes read, for each part.
    pub fn read_edid(
        &self,
        block: u8,
        out: &mut [u8; crate::edid::BLOCK_BYTES],
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> Result<(), AuxError> {
        for (index, chunk) in out.chunks_mut(AUX_CHUNK).enumerate() {
            let offset = usize::from(block) * crate::edid::BLOCK_BYTES + index * AUX_CHUNK;
            let mut offset = [offset as u8];
            self.transaction(0, EDID_ADDRESS, &mut offset, keep_waiting, pause)?;
            self.transaction(AUX_READ, EDID_ADDRESS, chunk, keep_waiting, pause)?;
        }
        Ok(())
    }

    /// Sets the link to DPCD rate code `rate` (RBR or HBR) on `lanes` lanes: whether the PLL
    /// locked at that rate.
    pub fn set_link(
        &self,
        rate: u8,
        lanes: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        if !RATE_CODES.contains(&rate) {
            return false;
        }
        self.regs.write32(LINK_RATE, u32::from(rate));
        if !wait(
            &self.regs,
            DEBUG,
            &|value| value & PLL_LOCKED != 0,
            keep_waiting,
        ) {
            return false;
        }
        self.modify(PHY_TEST, 0, MACRO_RESET);
        pause(10);
        self.modify(PHY_TEST, MACRO_RESET, 0);
        self.regs.write32(LANE_COUNT, u32::from(lanes));
        true
    }

    /// Sends training pattern `pattern` (1 or 2), or pixels, scrambled, with 0.
    pub fn send_pattern(&self, pattern: u8) {
        let value = match pattern {
            1 | 2 => SCRAMBLING_OFF | u32::from(pattern),
            _ => 0,
        };
        self.regs.write32(TRAINING_PATTERN, value);
    }

    /// Drives `lanes` lanes at `drive`.
    pub fn set_drive(&self, drive: Drive, lanes: u8) {
        let mut value = u32::from(drive.swing) | u32::from(drive.pre_emphasis) << 3;
        if drive.swing == 3 {
            value |= 1 << 2;
        }
        if drive.pre_emphasis == 3 {
            value |= 1 << 5;
        }
        for lane in 0..usize::from(lanes) {
            self.regs.write32(LANE_TRAINING + 4 * lane, value);
        }
    }

    fn checked_twice(&self, register: usize, bit: u32) -> bool {
        let value = self.regs.read32(register);
        self.regs.write32(register, value);
        self.regs.read32(register) & bit != 0
    }

    /// Takes the VOP's pixels in as a slave stream with `timing`'s sync polarities and sends
    /// them: whether the stream's clock was found and the stream ran before `keep_waiting`
    /// gave up. `pause` waits the microseconds it is given.
    pub fn start_video(
        &self,
        timing: &crate::edid::Timing,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        self.regs.write32(COMMON_STATUS_1, VIDEO_CHANGES);
        self.regs.write32(SYSTEM_1, 0);
        self.regs.write32(SYSTEM_2, CHANGE_CRITERIA_4);
        self.regs.write32(SYSTEM_3, 0);
        self.regs
            .write32(VIDEO_CONTROL_8, RESOLUTION_THRESHOLDS);
        self.modify(FUNCTIONS_1, VIDEO_CAPTURE_OFF | VIDEO_FIFO_OFF, 0);
        let mut polarity = 0;
        if !timing.vertical_sync_positive {
            polarity |= VSYNC_LOW;
        }
        if !timing.horizontal_sync_positive {
            polarity |= HSYNC_LOW;
        }
        self.modify(
            VIDEO_CONTROL_10,
            INTERLACED | VSYNC_LOW | HSYNC_LOW,
            polarity,
        );
        self.regs.write32(GENERAL, SLAVE_VIDEO_SPDIF_AUDIO);
        self.regs
            .write32(VIDEO_CONTROL_2, EIGHT_BITS_A_COMPONENT);
        self.modify(VIDEO_CONTROL_3, YCC_COEFFICIENT, 0);
        let clock_found = loop {
            let detected = self.checked_twice(SYSTEM_1, STREAM_CLOCK_DETECTED);
            let changed = self.checked_twice(SYSTEM_2, STREAM_CLOCK_CHANGED);
            if detected && !changed {
                break true;
            }
            if !keep_waiting() {
                break false;
            }
            pause(1000);
        };
        if !clock_found {
            return false;
        }
        self.modify(SYSTEM_4, FIXED_M, 0);
        for (register, value) in N_VIDEO.into_iter().zip([0x00, 0x80, 0x00]) {
            self.regs.write32(register, value);
        }
        self.modify(VIDEO_CONTROL_10, TIMING_FROM_REGISTERS, 0);
        self.modify(VIDEO_CONTROL_1, VIDEO_MUTED, 0);
        self.modify(GENERAL, VIDEO_MODE_MASK, VIDEO_MODE_MASK);
        self.modify(VIDEO_CONTROL_1, 0, VIDEO_ENABLED);
        let mut steady = 0;
        for _ in 0..STREAM_CHECKS {
            match self.checked_twice(SYSTEM_3, STREAM_VALID) {
                true => steady += 1,
                false => steady = 0,
            }
            if steady > 10 {
                return true;
            }
            pause(1000);
        }
        true
    }
}

/// A link to train: the transmitter's patterns and AUX channel.
pub struct AnalogixLink<'a, R: RegisterIo> {
    pub dp: &'a AnalogixDp<R>,
    pub lanes: u8,
    pub pause: &'a mut dyn FnMut(u32),
    pub keep_waiting: &'a mut dyn FnMut() -> bool,
}

impl<R: RegisterIo> core::fmt::Debug for AnalogixLink<'_, R> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("AnalogixLink")
    }
}

impl<R: RegisterIo> Link for AnalogixLink<'_, R> {
    fn send_pattern(&mut self, pattern: u8) {
        self.dp.send_pattern(pattern);
    }

    fn set_drive(&mut self, drive: Drive) {
        self.dp.set_drive(drive, self.lanes);
    }

    fn pause(&mut self, microseconds: u32) {
        (self.pause)(microseconds);
    }

    fn read(&mut self, address: u32, out: &mut [u8]) -> bool {
        self.dp
            .read_dpcd(address, out, &mut *self.keep_waiting, &mut *self.pause)
            .is_ok()
    }

    fn write(&mut self, address: u32, bytes: &[u8]) -> bool {
        self.dp
            .write_dpcd(address, bytes, &mut *self.keep_waiting, &mut *self.pause)
            .is_ok()
    }
}

/// Trains `dp`'s link at DPCD rate code `rate` on `lanes` lanes.
pub fn train(
    dp: &AnalogixDp<impl RegisterIo>,
    rate: u8,
    lanes: u8,
    keep_waiting: &mut dyn FnMut() -> bool,
    pause: &mut dyn FnMut(u32),
) -> bool {
    let mut link = AnalogixLink {
        dp,
        lanes,
        pause,
        keep_waiting,
    };
    display_port::train(&mut link, usize::from(lanes), rate).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_dpcd_read_goes_through_the_buffer_after_the_reply() {
        let regs = FakeRegs::default();
        regs.script_reads(STATUS, &[REPLY_RECEIVED, 0]);
        regs.script_reads(BUFFER, &[0x0a]);
        regs.script_reads(BUFFER + 4, &[0x84]);
        let dp = AnalogixDp::new(regs);
        let mut caps = [0u8; 2];
        dp.read_dpcd(0x001, &mut caps, &mut || false, &mut |_| {})
            .unwrap();
        assert_eq!(caps, [0x0a, 0x84]);
        let writes = dp.regs.writes();
        assert!(writes.contains(&(AUX_CONTROL_1, AUX_NATIVE | AUX_READ | 1 << 4)));
        assert!(writes.contains(&(AUX_ADDRESS[0], 0x01)));
        assert!(writes.contains(&(AUX_CONTROL_2, AUX_RUN)));
    }

    #[test]
    fn only_rbr_and_hbr_are_reached_and_the_drive_marks_the_maximum() {
        let regs = FakeRegs::default();
        regs.script_reads(DEBUG, &[PLL_LOCKED]);
        let dp = AnalogixDp::new(regs);
        assert!(!dp.set_link(0x14, 4, &mut || false, &mut |_| {}));
        assert!(dp.set_link(0x0a, 4, &mut || false, &mut |_| {}));
        dp.set_drive(
            Drive {
                swing: 3,
                pre_emphasis: 0,
            },
            2,
        );
        let writes = dp.regs.writes();
        assert!(writes.contains(&(LINK_RATE, 0x0a)));
        assert!(writes.contains(&(LANE_COUNT, 4)));
        assert!(writes.contains(&(LANE_TRAINING + 4, 3 | 1 << 2)));
    }
}
