//! The DesignWare MIPI DSI host with the RK3399's own D-PHY (#222), in video mode for a panel
//! that needs no commands of its own: the lane rate set a quarter above the pixels' bit rate,
//! the D-PHY's PLL divided from the 24 MHz reference to it and its analog block programmed
//! through the host's PHY test interface, the host's DPI, packet and timing registers set from
//! the panel's timing, counted in lane byte clocks, and the host powered up sending video with
//! a continuous high-speed clock. A panel that needs commands first gets them in low power in
//! command mode, through the host's generic header and payload FIFOs, before video starts;
//! reads turn the bus around and come back through the payload FIFO (#227).

use super::mipi_dsi::{self, Packet, Step};
use crate::io::RegisterIo;

/// The device tree `compatible` string of the RK3399's DSI hosts.
pub const RK3399_COMPATIBLE: &[u8] = b"rockchip,rk3399-mipi-dsi";

/// The device tree `compatible` string of the RK3566's and RK3568's DSI hosts, whose D-PHY
/// is a block of its own.
pub const RK3568_COMPATIBLE: &[u8] = b"rockchip,rk3568-mipi-dsi";

const EXTERNAL_PHY_SWITCHING: (u32, u32, u32, u32) = (0x40, 0x40, 0x10, 0x14);

const POWER: usize = 0x04;
const POWERED_UP: u32 = 1 << 0;
const CLOCK_MANAGER: usize = 0x08;
const DPI_CHANNEL: usize = 0x0c;
const DPI_COLOR: usize = 0x10;
const COLOR_24_BITS: u32 = 0x5;
const DPI_POLARITY: usize = 0x14;
const HSYNC_LOW: u32 = 1 << 2;
const VSYNC_LOW: u32 = 1 << 1;
const PACKET_HANDLER: usize = 0x2c;
const PACKET_CHECKS_AND_EOTP: u32 = 1 << 4 | 1 << 3 | 1 << 2 | 1 << 0;
const MODE: usize = 0x34;
const VIDEO_MODE: u32 = 0;
const COMMAND_MODE: u32 = 1 << 0;
const VIDEO_CONFIG: usize = 0x38;
const LOW_POWER_EVERYWHERE: u32 = 0x3f << 8;
const BURST: u32 = 0x2;
const SYNC_PULSES: u32 = 0x0;
const PACKET_SIZE: usize = 0x3c;
const HSYNC_TIME: usize = 0x48;
const HBACK_TIME: usize = 0x4c;
const LINE_TIME: usize = 0x50;
const VSYNC_LINES: usize = 0x54;
const VBACK_LINES: usize = 0x58;
const VFRONT_LINES: usize = 0x5c;
const VACTIVE_LINES: usize = 0x60;
const COMMAND_MODE_CONFIG: usize = 0x68;
const COMMANDS_IN_LOW_POWER: u32 = 1 << 24 | 0xf << 16 | 0x7f << 8;
const GENERIC_HEADER: usize = 0x6c;
const GENERIC_PAYLOAD: usize = 0x70;
const COMMAND_STATUS: usize = 0x74;
const COMMAND_FIFO_EMPTY: u32 = 1 << 0;
const COMMAND_FIFO_FULL: u32 = 1 << 1;
const PAYLOAD_WRITE_EMPTY: u32 = 1 << 2;
const PAYLOAD_WRITE_FULL: u32 = 1 << 3;
const PAYLOAD_READ_EMPTY: u32 = 1 << 4;
const READ_BUSY: u32 = 1 << 6;
const TIMEOUTS: usize = 0x78;
const TURNAROUND_TIMEOUT: usize = 0x8c;
const LOW_POWER_CLOCK: usize = 0x94;
const HIGH_SPEED_CLOCK: u32 = 1 << 0;
const PHY_CLOCK_TIMES: usize = 0x98;
const PHY_DATA_TIMES: usize = 0x9c;
const PHY_RESET: usize = 0xa0;
const PHY_RUNNING: u32 = 1 << 3 | 1 << 2 | 1 << 1 | 1 << 0;
const PHY_INTERFACE: usize = 0xa4;
const PHY_STATUS: usize = 0xb0;
const PHY_LOCKED: u32 = 1 << 0;
const CLOCK_LANE_STOPPED: u32 = 1 << 2;
const PHY_TEST_0: usize = 0xb4;
const TEST_CLOCK: u32 = 1 << 1;
const TEST_CLEAR: u32 = 1 << 0;
const PHY_TEST_1: usize = 0xb8;
const TEST_ENABLE: u32 = 1 << 16;
const INTERRUPT_STATUS: [usize; 2] = [0xbc, 0xc0];
const INTERRUPT_MASK: [usize; 2] = [0xc4, 0xc8];
const PHY_READ_TIME: usize = 0xf4;
const VERSION: usize = 0x00;
const VERSION_1_31: u32 = 0x3133_3100;
const ESCAPE_CLOCK_MHZ: u32 = 20;
const MINIMUM_LANE_CLOCKS: [u32; 4] = [10, 5, 4, 3];

const REFERENCE_HZ: u64 = 24_000_000;
const LOWEST_VCO_HZ: u64 = 80_000_000;
const HIGHEST_VCO_HZ: u64 = 1_500_000_000;
const HIGHEST_LANE_MBPS: u32 = 1500;

const PLL_RANGES: [(u32, u8, u8, u8); 39] = [
    (89, 0x00, 0x1, 0x02),
    (99, 0x10, 0x1, 0x02),
    (109, 0x20, 0x1, 0x02),
    (129, 0x01, 0x1, 0x01),
    (139, 0x11, 0x1, 0x01),
    (149, 0x21, 0x1, 0x01),
    (169, 0x02, 0x9, 0x02),
    (179, 0x12, 0x9, 0x02),
    (199, 0x22, 0x9, 0x02),
    (219, 0x03, 0x2, 0x02),
    (239, 0x13, 0x2, 0x02),
    (249, 0x23, 0x2, 0x02),
    (269, 0x04, 0x9, 0x04),
    (299, 0x14, 0x9, 0x04),
    (329, 0x05, 0x1, 0x01),
    (359, 0x15, 0x1, 0x01),
    (399, 0x25, 0x1, 0x01),
    (449, 0x06, 0x6, 0x04),
    (499, 0x16, 0x6, 0x04),
    (549, 0x07, 0x6, 0x08),
    (599, 0x17, 0x6, 0x08),
    (649, 0x08, 0x6, 0x04),
    (699, 0x18, 0x6, 0x04),
    (749, 0x09, 0x6, 0x04),
    (799, 0x19, 0x6, 0x04),
    (849, 0x29, 0x6, 0x04),
    (899, 0x39, 0x6, 0x04),
    (949, 0x0a, 0xb, 0x10),
    (999, 0x1a, 0xb, 0x10),
    (1049, 0x2a, 0xb, 0x10),
    (1099, 0x3a, 0xb, 0x10),
    (1149, 0x0b, 0xb, 0x08),
    (1199, 0x1b, 0xb, 0x08),
    (1249, 0x2b, 0xb, 0x08),
    (1299, 0x3b, 0xb, 0x08),
    (1349, 0x0c, 0xb, 0x08),
    (1399, 0x1c, 0xb, 0x08),
    (1449, 0x2c, 0xb, 0x08),
    (1500, 0x3c, 0xb, 0x08),
];

const SWITCHING_TIMES: [(u32, u32, u32, u32, u32); 39] = [
    (90, 32, 20, 26, 13),
    (100, 35, 23, 28, 14),
    (110, 32, 22, 26, 13),
    (130, 31, 20, 27, 13),
    (140, 33, 22, 26, 14),
    (150, 33, 21, 26, 14),
    (170, 32, 20, 27, 13),
    (180, 36, 23, 30, 15),
    (200, 40, 22, 33, 15),
    (220, 40, 22, 33, 15),
    (240, 44, 24, 36, 16),
    (250, 48, 24, 38, 17),
    (270, 48, 24, 38, 17),
    (300, 50, 27, 41, 18),
    (330, 56, 28, 45, 18),
    (360, 59, 28, 48, 19),
    (400, 61, 30, 50, 20),
    (450, 67, 31, 55, 21),
    (500, 73, 31, 59, 22),
    (550, 79, 36, 63, 24),
    (600, 83, 37, 68, 25),
    (650, 90, 38, 73, 27),
    (700, 95, 40, 77, 28),
    (750, 102, 40, 84, 28),
    (800, 106, 42, 87, 30),
    (850, 113, 44, 93, 31),
    (900, 118, 47, 98, 32),
    (950, 124, 47, 102, 34),
    (1000, 130, 49, 107, 35),
    (1050, 135, 51, 111, 37),
    (1100, 139, 51, 114, 38),
    (1150, 146, 54, 120, 40),
    (1200, 153, 57, 125, 41),
    (1250, 158, 58, 130, 42),
    (1300, 163, 58, 135, 44),
    (1350, 168, 60, 140, 45),
    (1400, 172, 64, 144, 47),
    (1450, 176, 65, 148, 48),
    (1500, 181, 66, 153, 50),
];

/// The D-PHY's lane rate and the PLL dividers that reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneClock {
    pub mbps: u32,
    pub input_divider: u32,
    pub feedback_divider: u32,
}

/// The lane clock for `pixel_khz` of 24-bit pixels on `lanes` lanes: a quarter above the bit
/// rate, reached from the 24 MHz reference.
pub fn lane_clock(pixel_khz: u32, lanes: u32) -> Option<LaneClock> {
    let pixel_mhz = pixel_khz.div_ceil(1000);
    let wanted = pixel_mhz * (24 / lanes.clamp(1, 4)) * 10 / 8;
    if wanted >= HIGHEST_LANE_MBPS {
        return None;
    }
    let target_hz = u64::from(wanted) * 1_000_000;
    let lowest_divider = REFERENCE_HZ.div_ceil(40_000_000);
    let highest_divider = REFERENCE_HZ / 5_000_000;
    let mut best: Option<(u64, LaneClock)> = None;
    for input_divider in lowest_divider..=highest_divider {
        let feedback = target_hz * input_divider / REFERENCE_HZ;
        if !(6..=512).contains(&feedback) {
            continue;
        }
        let feedback = feedback + feedback % 2;
        let reached = feedback * REFERENCE_HZ / input_divider;
        if !(LOWEST_VCO_HZ..=HIGHEST_VCO_HZ).contains(&reached) {
            continue;
        }
        let miss = reached.abs_diff(target_hz);
        if best.is_none_or(|(least, _)| miss < least) {
            best = Some((
                miss,
                LaneClock {
                    mbps: reached.div_ceil(1_000_000) as u32,
                    input_divider: input_divider as u32,
                    feedback_divider: feedback as u32,
                },
            ));
        }
    }
    best.map(|(_, clock)| clock)
}

/// One DSI host, through its registers in `regs`.
#[derive(Debug)]
pub struct DwMipiDsi<R: RegisterIo> {
    regs: R,
    external_phy: bool,
}

impl<R: RegisterIo> DwMipiDsi<R> {
    pub const fn new(regs: R) -> Self {
        Self {
            regs,
            external_phy: false,
        }
    }

    /// A host whose D-PHY is a block of its own, already powered at the lane rate.
    pub const fn with_external_phy(regs: R) -> Self {
        Self {
            regs,
            external_phy: true,
        }
    }

    fn phy_write(&self, code: u8, data: u8) {
        self.regs
            .write32(PHY_TEST_0, TEST_CLOCK);
        self.regs
            .write32(PHY_TEST_1, TEST_ENABLE | u32::from(code));
        self.regs.write32(PHY_TEST_0, 0);
        self.regs.write32(PHY_TEST_1, u32::from(data));
        self.regs
            .write32(PHY_TEST_0, TEST_CLOCK);
    }

    fn program_phy(&self, clock: LaneClock) {
        let mbps = clock.mbps;
        let vco = match mbps < 200 {
            true => 0,
            false => (mbps + 100) / 200,
        };
        let (_, range, charge_pump, filter) = PLL_RANGES
            .iter()
            .copied()
            .find(|&(top, ..)| top >= mbps)
            .unwrap_or(PLL_RANGES[PLL_RANGES.len() - 1]);
        let byte_clocks = |ns: u32| (ns * mbps / 8).div_ceil(1000) as u8;
        let unit_intervals = |ns: u32| (ns * mbps).div_ceil(1000) as u8;
        let feedback = clock.feedback_divider - 1;
        let writes = [
            (0x10, 1 << 7 | ((vco & 0x7) << 3) as u8 | 1 << 1 | 1 << 0),
            (0x11, charge_pump & 0xf),
            (0x12, 1 << 7 | 1 << 6 | (filter & 0x3f)),
            (0x44, (range & 0x3f) << 1),
            (0x17, ((clock.input_divider - 1) & 0x7f) as u8),
            (0x18, (feedback & 0x1f) as u8),
            (0x19, 1 << 5 | 1 << 4),
            (0x18, 1 << 7 | ((feedback >> 5) & 0xf) as u8),
            (0x19, 1 << 5 | 1 << 4),
            (0x22, 0x7),
            (0x22, 1 << 7 | 0x7),
            (0x20, 1 << 6 | 1 << 3 | 1 << 2 | 1 << 0),
            (0x21, 1 << 5 | 0x7 << 2 | 1 << 0),
            (0x21, 1 << 7 | 1 << 6 | 0x7 << 2 | 1 << 1 | 1 << 0),
            (0x60, 1 << 7 | byte_clocks(500)),
            (0x61, 1 << 7 | unit_intervals(40)),
            (0x62, 1 << 6 | byte_clocks(300)),
            (0x63, 1 << 7 | unit_intervals(100)),
            (0x64, 1 << 5 | byte_clocks(100)),
            (0x65, 1 << 5 | (byte_clocks(60) + 7)),
            (0x70, 1 << 7 | byte_clocks(500)),
            (0x71, 1 << 7 | (unit_intervals(50) + 20)),
            (0x72, 1 << 6 | (byte_clocks(140) + 2)),
            (0x73, 1 << 7 | (unit_intervals(60) + 8)),
            (0x74, 1 << 5 | byte_clocks(100)),
        ];
        for (code, data) in writes {
            self.phy_write(code, data);
        }
    }

    fn line_clocks(&self, pixels: u32, timing: &crate::edid::Timing, lanes: u32) -> u32 {
        let bits = u64::from(pixels) * u64::from(timing.clock_khz) * 24;
        let total = bits / (u64::from(lanes) * 8);
        let clocks = total.div_ceil(u64::from(timing.clock_khz.max(1))) as u32;
        clocks.max(MINIMUM_LANE_CLOCKS[(lanes as usize - 1).min(3)])
    }

    /// Sends `timing` in burst video mode on `lanes` lanes (1 to 4) at `clock`: whether the
    /// D-PHY locked and its clock lane reached its stop state before `keep_waiting` gave up.
    pub fn set_mode(
        &self,
        timing: &crate::edid::Timing,
        lanes: u32,
        clock: LaneClock,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        if !self.prepare(timing, lanes, clock, keep_waiting) {
            return false;
        }
        self.start_video(true);
        true
    }

    fn wait_status(
        &self,
        ready: &dyn Fn(u32) -> bool,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        loop {
            if ready(self.regs.read32(COMMAND_STATUS)) {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Sends `packet` through the generic FIFOs: whether both emptied before `keep_waiting`
    /// gave up.
    pub fn send(&self, packet: &Packet<'_>, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        for chunk in packet.payload.chunks(4) {
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            self.regs
                .write32(GENERIC_PAYLOAD, u32::from_le_bytes(word));
            if !self.wait_status(&|status| status & PAYLOAD_WRITE_FULL == 0, keep_waiting) {
                return false;
            }
        }
        if !self.wait_status(&|status| status & COMMAND_FIFO_FULL == 0, keep_waiting) {
            return false;
        }
        let header = u32::from_le_bytes([packet.data_type, packet.header[0], packet.header[1], 0]);
        self.regs.write32(GENERIC_HEADER, header);
        let drained = COMMAND_FIFO_EMPTY | PAYLOAD_WRITE_EMPTY;
        self.wait_status(&|status| status & drained == drained, keep_waiting)
    }

    /// Reads DCS register `command` into `out` (up to 16 bytes), the bus turned around for
    /// the panel's answer: whether it came before `keep_waiting` gave up.
    pub fn read_dcs(
        &self,
        command: u8,
        out: &mut [u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let Ok(length) = u16::try_from(out.len()) else {
            return false;
        };
        if !self.send(&mipi_dsi::maximum_return_size(length), keep_waiting)
            || !self.send(&mipi_dsi::dcs_read(command), keep_waiting)
            || !self.wait_status(&|status| status & READ_BUSY == 0, keep_waiting)
        {
            return false;
        }
        for chunk in out.chunks_mut(4) {
            if !self.wait_status(&|status| status & PAYLOAD_READ_EMPTY == 0, keep_waiting) {
                return false;
            }
            let word = self.regs.read32(GENERIC_PAYLOAD).to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
        true
    }

    /// Runs a panel's power-on `steps` in low power: whether every write went out. `pause`
    /// waits the microseconds it is given.
    pub fn run(
        &self,
        steps: &[Step],
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        steps.iter().all(|step| match *step {
            Step::Write(_) | Step::GenericWrite(_) => {
                mipi_dsi::packet_of(step).is_some_and(|packet| self.send(&packet, keep_waiting))
            }
            Step::Pause(milliseconds) => {
                pause(milliseconds * 1000);
                true
            }
        })
    }

    /// Switches the host from commands to video: burst video, or sync pulses for a panel that
    /// takes no burst, with the clock lane in high speed.
    pub fn start_video(&self, burst: bool) {
        let mode = match burst {
            true => BURST,
            false => SYNC_PULSES,
        };
        self.regs.write32(POWER, 0);
        self.regs
            .write32(VIDEO_CONFIG, LOW_POWER_EVERYWHERE | mode);
        self.regs.write32(MODE, VIDEO_MODE);
        self.regs
            .write32(LOW_POWER_CLOCK, HIGH_SPEED_CLOCK);
        self.regs.write32(POWER, POWERED_UP);
    }

    /// Readies the host and its D-PHY for `timing` on `lanes` lanes (1 to 4) at `clock` and
    /// powers it up in command mode, commands going out in low power: whether the D-PHY locked
    /// and its clock lane reached its stop state before `keep_waiting` gave up.
    pub fn prepare(
        &self,
        timing: &crate::edid::Timing,
        lanes: u32,
        clock: LaneClock,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let lanes = lanes.clamp(1, 4);
        let escape_divider = (clock.mbps >> 3) / ESCAPE_CLOCK_MHZ + 1;
        self.regs.write32(POWER, 0);
        self.regs.write32(CLOCK_MANAGER, escape_divider & 0xff);
        let mut polarity = 0;
        if !timing.vertical_sync_positive {
            polarity |= VSYNC_LOW;
        }
        if !timing.horizontal_sync_positive {
            polarity |= HSYNC_LOW;
        }
        let h_total = timing.width + timing.horizontal_blank;
        let h_front_and_sync = timing.horizontal_sync_offset + timing.horizontal_sync_width;
        let v_front_and_sync = timing.vertical_sync_offset + timing.vertical_sync_width;
        let h_back = timing.horizontal_blank - h_front_and_sync;
        let v_back = timing.vertical_blank - v_front_and_sync;
        let writes = [
            (DPI_CHANNEL, 0),
            (DPI_COLOR, COLOR_24_BITS),
            (DPI_POLARITY, polarity),
            (PACKET_HANDLER, PACKET_CHECKS_AND_EOTP),
            (VIDEO_CONFIG, LOW_POWER_EVERYWHERE | BURST),
            (PACKET_SIZE, timing.width & 0x3fff),
            (TIMEOUTS, 0),
            (TURNAROUND_TIMEOUT, 0xd00),
            (MODE, COMMAND_MODE),
            (LINE_TIME, self.line_clocks(h_total, timing, lanes)),
            (
                HSYNC_TIME,
                self.line_clocks(timing.horizontal_sync_width, timing, lanes),
            ),
            (HBACK_TIME, self.line_clocks(h_back, timing, lanes)),
            (VACTIVE_LINES, timing.height),
            (VSYNC_LINES, timing.vertical_sync_width),
            (VFRONT_LINES, timing.vertical_sync_offset),
            (VBACK_LINES, v_back),
            (PHY_RESET, 0),
            (PHY_TEST_0, 0),
            (PHY_TEST_0, TEST_CLEAR),
            (PHY_TEST_0, 0),
        ];
        for (register, value) in writes {
            self.regs.write32(register, value);
        }
        let (clock_lp2hs, clock_hs2lp, data_lp2hs, data_hs2lp) = match self.external_phy {
            true => EXTERNAL_PHY_SWITCHING,
            false => {
                let (_, clock_lp2hs, clock_hs2lp, data_lp2hs, data_hs2lp) = SWITCHING_TIMES
                    .iter()
                    .copied()
                    .find(|&(top, ..)| clock.mbps < top)
                    .unwrap_or(SWITCHING_TIMES[SWITCHING_TIMES.len() - 1]);
                (clock_lp2hs, clock_hs2lp, data_lp2hs, data_hs2lp)
            }
        };
        if self.regs.read32(VERSION) & !0xff >= VERSION_1_31 {
            self.regs
                .write32(PHY_DATA_TIMES, data_hs2lp << 16 | data_lp2hs);
            self.regs.write32(PHY_READ_TIME, 10_000);
        } else {
            self.regs.write32(
                PHY_DATA_TIMES,
                (data_hs2lp & 0xff) << 24 | (data_lp2hs & 0xff) << 16 | 10_000 & 0x7fff,
            );
        }
        self.regs
            .write32(PHY_CLOCK_TIMES, clock_hs2lp << 16 | clock_lp2hs);
        self.regs
            .write32(PHY_INTERFACE, 0x20 << 8 | (lanes - 1));
        for status in INTERRUPT_STATUS {
            self.regs.read32(status);
        }
        for mask in INTERRUPT_MASK {
            self.regs.write32(mask, 0);
        }
        if !self.external_phy {
            self.program_phy(clock);
        }
        self.regs.write32(PHY_RESET, PHY_RUNNING);
        let mut ready = |bit: u32| loop {
            if self.regs.read32(PHY_STATUS) & bit != 0 {
                break true;
            }
            if !keep_waiting() {
                break false;
            }
            core::hint::spin_loop();
        };
        if !ready(PHY_LOCKED) || !ready(CLOCK_LANE_STOPPED) {
            return false;
        }
        self.regs.write32(POWER, 0);
        self.regs
            .write32(COMMAND_MODE_CONFIG, COMMANDS_IN_LOW_POWER);
        self.regs.write32(MODE, COMMAND_MODE);
        self.regs.write32(LOW_POWER_CLOCK, 0);
        self.regs.write32(POWER, POWERED_UP);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_1080p_panel_on_four_lanes_runs_its_lanes_a_quarter_above_its_bits() {
        let clock = lane_clock(148_500, 4).unwrap();
        assert!(clock.mbps >= 1110 && clock.mbps <= 1120);
        assert_eq!(clock.feedback_divider % 2, 0);
        assert!(lane_clock(400_000, 1).is_none());
    }

    #[test]
    fn video_mode_starts_once_the_phy_locks_and_its_clock_lane_stops() {
        let regs = FakeRegs::default();
        regs.script_reads(PHY_STATUS, &[PHY_LOCKED, CLOCK_LANE_STOPPED]);
        let dsi = DwMipiDsi::new(regs);
        let timing = crate::edid::Timing {
            clock_khz: 148_500,
            width: 1080,
            height: 1920,
            horizontal_blank: 120,
            vertical_blank: 30,
            horizontal_sync_offset: 40,
            horizontal_sync_width: 20,
            vertical_sync_offset: 10,
            vertical_sync_width: 4,
            horizontal_sync_positive: true,
            vertical_sync_positive: true,
        };
        let clock = lane_clock(148_500, 4).unwrap();
        assert!(dsi.set_mode(&timing, 4, clock, &mut || false));
        let writes = dsi.regs.writes();
        assert!(writes.contains(&(PACKET_SIZE, 1080)));
        assert!(writes.contains(&(PHY_INTERFACE, 0x20 << 8 | 3)));
        assert!(writes.contains(&(VBACK_LINES, 16)));
        assert!(writes.contains(&(LINE_TIME, 900)));
        assert_eq!(writes.last(), Some(&(POWER, POWERED_UP)));
    }

    #[test]
    fn a_long_dcs_write_fills_the_payload_fifo_then_the_header() {
        let regs = FakeRegs::default();
        regs.script_reads(COMMAND_STATUS, &[0, 0, 0, COMMAND_FIFO_EMPTY | PAYLOAD_WRITE_EMPTY]);
        let dsi = DwMipiDsi::new(regs);
        let packet = mipi_dsi::dcs_write(&[0xb9, 0xff, 0x83, 0x94, 0x01]).unwrap();
        assert!(dsi.send(&packet, &mut || false));
        let writes = dsi.regs.writes();
        assert_eq!(
            writes,
            vec![
                (GENERIC_PAYLOAD, 0x9483_ffb9),
                (GENERIC_PAYLOAD, 0x01),
                (GENERIC_HEADER, 0x0005_39),
            ]
        );
    }

}
