//! Qualcomm's DSI output on the MSM8916 (#224): the 6G DSI host in video mode, its 28 nm D-PHY
//! and that PHY's PLL, and the global clock controller's byte, pixel and escape clocks taken
//! from the PLL. The PLL runs at a whole multiple of the lane bit rate between 350 and 750 MHz,
//! from the 19.2 MHz crystal (doubled for a fractional multiple); its first post-divider, a fixed
//! halving and a fixed quartering give the byte clock and its third post-divider the pixel
//! clock. The D-PHY's lane timings are placed between the MIPI D-PHY limits, in bit periods. The
//! 6G host's registers sit four bytes above their older place.

use super::mipi_dsi::{Packet, Step};
use crate::io::RegisterIo;

/// The device tree `compatible` strings of the 6G DSI host and the MSM8916's 28 nm PHY.
pub const HOST_COMPATIBLE: &[u8] = b"qcom,mdss-dsi-ctrl";

/// The device tree `compatible` string of the MSM8916's 28 nm D-PHY.
pub const PHY_COMPATIBLE: &[u8] = b"qcom,dsi-phy-28nm-lp";

/// The device tree `compatible` string of the 28 nm high-performance PHY of the MSM8974 and
/// APQ8084.
pub const HPM_PHY_COMPATIBLE: &[u8] = b"qcom,dsi-phy-28nm-hpm";

/// The device tree `compatible` string of the MSM8916's global clock controller.
pub const GCC_COMPATIBLE: &[u8] = b"qcom,gcc-msm8916";

const HOST_SHIFT: usize = 4;
const CONTROL: usize = 0x000;
const ENABLED: u32 = 1 << 0;
const VIDEO_MODE: u32 = 1 << 1;
const COMMAND_MODE: u32 = 1 << 2;
const LANE_0: u32 = 1 << 4;
const CLOCK_LANE: u32 = 1 << 8;
const VIDEO_CONFIG_0: usize = 0x00c;
const PULSE_MODE_HSA_HE: u32 = 1 << 28;
const BLANKING_LOW_POWER: u32 = 1 << 12 | 1 << 15;
const RGB888: u32 = 3 << 4;
const VIDEO_CONFIG_1: usize = 0x01c;
const ACTIVE_H: usize = 0x020;
const ACTIVE_V: usize = 0x024;
const TOTAL: usize = 0x028;
const ACTIVE_HSYNC: usize = 0x02c;
const ACTIVE_VSYNC_H: usize = 0x030;
const ACTIVE_VSYNC_V: usize = 0x034;
const COMMAND_CONFIG_0: usize = 0x03c;
const COMMAND_RGB888: u32 = 8;
const COMMAND_CONFIG_1: usize = 0x040;
const WRITE_MEMORY_START: u32 = 0x2c;
const WRITE_MEMORY_CONTINUE: u32 = 0x3c;
const INSERT_DCS_COMMAND: u32 = 1 << 16;
const STREAM_0_CONTROL: usize = 0x054;
const STREAM_0_TOTAL: usize = 0x058;
const DCS_LONG_WRITE: u32 = 0x39;
const BLOCK_DMA_WITHIN_FRAME: u32 = 1 << 12;
const MDP_CONTROL_2: usize = 0x1b4;
const BURST_MODE: u32 = 1 << 16;
const VIDEO_COMPRESSION: usize = 0x29c;
const COMPRESSED_PIXEL_STREAM: u32 = 0x0b;
const COMMAND_COMPRESSION: usize = 0x2a4;
const COMMAND_COMPRESSION_2: usize = 0x2a8;
const COMPRESSION_ENABLED: u32 = 1 << 0;
const COMMAND_DMA: usize = 0x038;
const DMA_FROM_FRAME_LOW_POWER: u32 = 1 << 28 | 1 << 26;
const DMA_BASE: usize = 0x044;
const DMA_LENGTH: usize = 0x048;
const TRIGGER: usize = 0x080;
const TRIGGER_DMA: usize = 0x08c;
const INTERRUPTS: usize = 0x10c;
const DMA_DONE: u32 = 1 << 0;
const DMA_DONE_ENABLED: u32 = 1 << 1;
const LAST_PACKET: u8 = 1 << 7;
const LONG_PACKET: u8 = 1 << 6;
const PACKET_HEADER_BYTES: usize = 4;
const SOFTWARE_DMA_TRIGGER: u32 = 4;
const TEAR_EFFECT: u32 = 1 << 31;
const LANE_CONTROL: usize = 0x0a8;
const CLOCK_LANE_HIGH_SPEED: u32 = 1 << 28;
const HIGH_SPEED_FROM_PHY: u32 = 1 << 24;
const LANE_SWAP: usize = 0x0ac;
const CLOCK_TIMING: usize = 0x0c0;
const END_OF_TRANSMISSION: usize = 0x0c8;
const ERROR_MASK: usize = 0x108;
const ERRORS_MASKED: u32 = 0x13ff_3fe0;
const RESET: usize = 0x114;
const CLOCKS: usize = 0x118;
const ALL_CLOCKS: u32 = 0x23f;
const HALF_MASK: u32 = 0xfff;

const PLL_REFERENCE_HZ: u64 = 19_200_000;
const LOWEST_VCO_HZ: u64 = 350_000_000;
const HIGHEST_VCO_HZ: u64 = 750_000_000;
const LOOP_FILTER: [(u64, u32); 10] = [
    (479_500_000, 8),
    (480_000_000, 11),
    (575_500_000, 8),
    (576_000_000, 12),
    (610_500_000, 8),
    (659_500_000, 9),
    (671_500_000, 10),
    (672_000_000, 14),
    (708_500_000, 10),
    (750_000_000, 11),
];

const PLL_REFERENCE: usize = 0x000;
const PLL_POST_DIVIDER_1: usize = 0x004;
const PLL_CHARGE_PUMP: usize = 0x008;
const PLL_LOOP_FILTER: usize = 0x00c;
const PLL_POWER_GENERATOR: usize = 0x014;
const PLL_GLOBAL: usize = 0x020;
const PLL_POWERED: u32 = 1 << 0;
const PLL_LDO_POWERED: u32 = 1 << 1;
const PLL_GENERATOR_POWERED: u32 = 1 << 2;
const PLL_RUNNING: u32 = 1 << 3;
const PLL_POST_DIVIDER_2: usize = 0x024;
const PLL_POST_DIVIDER_3: usize = 0x028;
const PLL_FILTER_RESISTANCE: usize = 0x02c;
const PLL_FILTER_CAPACITOR_1: usize = 0x030;
const PLL_FILTER_CAPACITOR_2: usize = 0x034;
const PLL_SIGMA_DELTA: [usize; 5] = [0x038, 0x03c, 0x040, 0x044, 0x048];
const SIGMA_DELTA_BYPASS: u32 = 1 << 6;
const PLL_LOCK_DETECT_2: usize = 0x064;
const PLL_TEST: usize = 0x068;
const PLL_CALIBRATION: [usize; 12] = [
    0x06c, 0x070, 0x074, 0x078, 0x07c, 0x080, 0x084, 0x088, 0x08c, 0x090, 0x094, 0x098,
];
const PLL_FUSES: usize = 0x09c;
const PLL_STATUS: usize = 0x0c0;
const PLL_READY: u32 = 1 << 0;

const LANE_STRIDE: usize = 0x40;
const LANE_CONFIGS: [usize; 5] = [0x00, 0x04, 0x08, 0x0c, 0x10];
const LANE_TEST_DATAPATH: usize = 0x14;
const LANE_DEBUG: usize = 0x18;
const LANE_STRENGTH_0: usize = 0x1c;
const LANE_STRENGTH_1: usize = 0x20;
const CLOCK_LANE_CONFIG_1: usize = 0x104;
const CLOCK_LANE_CONFIG_4: usize = 0x110;
const CLOCK_LANE_STRENGTH_0: usize = 0x11c;
const CLOCK_LANE_STRENGTH_1: usize = 0x120;
const TIMING: usize = 0x140;
const PHY_CONTROL_0: usize = 0x170;
const PHY_CONTROL_1: usize = 0x174;
const STRENGTH_0: usize = 0x184;
const STRENGTH_1: usize = 0x188;
const GLOBAL_TEST: usize = 0x1d4;
const HIGH_SPEED_BIT_CLOCK: u32 = 1 << 0;
const LDO_CONTROL: usize = 0x1dc;
const REGULATOR_CONTROLS: [usize; 6] = [0x00, 0x04, 0x08, 0x0c, 0x10, 0x14];
const REGULATOR_CALIBRATION: usize = 0x18;

const BYTE_ROOT: usize = 0x4d044;
const PIXEL_ROOT: usize = 0x4d000;
const ESCAPE_ROOT: usize = 0x4d05c;
const ROOT_CONFIGURATION: usize = 0x4;
const ROOT_UPDATE: u32 = 1 << 0;
const FROM_DSI_PLL: u32 = 1 << 8;
const ESCAPE_FROM_CRYSTAL: u32 = 0;
const VSYNC_ROOT: usize = 0x4d02c;
const VSYNC_BRANCH: usize = 0x4d090;
const BRANCHES: [usize; 7] = [
    0x4d07c, 0x4d080, 0x4d088, 0x4d090, 0x4d094, 0x4d084, 0x4d098,
];
const BRANCH_ENABLED: u32 = 1 << 0;
const CLOCK_OFF: u32 = 1 << 31;

/// The escape clock the host runs its low-power signalling from, in hertz.
pub const ESCAPE_HZ: u64 = 19_200_000;

/// The PLL's rate and its two post-dividers for one mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DsiClocks {
    pub vco_hz: u64,
    pub byte_divider: u32,
    pub pixel_divider: u32,
    pub bit_hz: u64,
}

/// The PLL setting that carries `pixel_khz` of 24-bit pixels on `lanes` lanes.
pub fn dsi_clocks(pixel_khz: u32, lanes: u32) -> Option<DsiClocks> {
    let lanes = lanes.clamp(1, 4);
    let bit_hz = u64::from(pixel_khz) * 1000 * 24 / u64::from(lanes);
    let byte_divider = (1..=16u64).find(|divider| bit_hz * divider >= LOWEST_VCO_HZ)?;
    let vco_hz = bit_hz * byte_divider;
    if vco_hz > HIGHEST_VCO_HZ {
        return None;
    }
    let pixel_divider = 24 * byte_divider / u64::from(lanes);
    (pixel_divider <= 256).then_some(DsiClocks {
        vco_hz,
        byte_divider: byte_divider as u32,
        pixel_divider: pixel_divider as u32,
        bit_hz,
    })
}

/// The D-PHY's lane timings, in bit periods less two, as its timing registers take them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneTimings {
    pub clock_prepare: u32,
    pub clock_zero: u32,
    pub clock_trail: u32,
    pub high_speed_prepare: u32,
    pub high_speed_zero: u32,
    pub high_speed_trail: u32,
    pub high_speed_exit: u32,
    pub high_speed_request: u32,
    pub clock_pre: u32,
    pub clock_post: u32,
}

fn periods(picoseconds: i64, ui: i64) -> i64 {
    (picoseconds + ui - 1).div_euclid(ui) - 2
}

fn between(lowest: i64, highest: i64, percent: i64, even: bool) -> u32 {
    let mut value = lowest + (highest - lowest).max(0) * percent / 100;
    if even && value % 2 != 0 {
        value += 1;
    }
    value.max(0) as u32
}

/// The lane timings for a lane rate of `bit_hz`, between the MIPI D-PHY limits.
pub fn lane_timings(bit_hz: u64) -> LaneTimings {
    let ui = (1_000_000_000_000 / bit_hz.max(1)) as i64;
    let low_power = (1_000_000_000_000 / ESCAPE_HZ) as i64;
    let slow_trail = match bit_hz > 180_000_000 {
        true => 10,
        false => 40,
    };
    let clock_prepare = between(periods(38_000, ui), periods(95_000, ui), 10, true);
    let prepare_time = (i64::from(clock_prepare) / 2 + 1) * 2 * ui;
    let clock_zero = between(periods(300_000 - prepare_time, ui), 511, 10, true);
    let trail_max = periods(105_000 + 12 * ui - 20_000, ui);
    let clock_trail = between(periods(60_000, ui), trail_max, slow_trail, true);
    let high_speed_prepare = between(
        periods(40_000 + 4 * ui, ui),
        periods(85_000 + 6 * ui, ui),
        10,
        true,
    );
    let hs_prepare_time = (i64::from(high_speed_prepare) / 2 + 1) * 2 * ui + 2 * ui;
    let zero_min = periods(145_000 + 10 * ui - hs_prepare_time, ui).max(24);
    let high_speed_zero = between(zero_min, 255, 10, true);
    let high_speed_trail = between(periods(60_000 + 4 * ui, ui), trail_max, slow_trail, true);
    let high_speed_exit = between(periods(100_000, ui), 255, 10, true);
    let request = low_power / ui;
    let high_speed_request = match request % 2 {
        1 => request,
        _ => (request - 2).max(0),
    } as u32;
    let exit_time = (i64::from(high_speed_exit) / 2 + 1) * 2 * ui;
    let post_min = (60_000 + 28 * ui - exit_time + 8 * ui - 1).div_euclid(8 * ui) - 1;
    let zero_time = (i64::from(clock_zero) / 2 + 1) * 2 * ui;
    let pre_time = prepare_time + zero_time + 8 * ui + low_power;
    let pre_min = (pre_time + 8 * ui - 1).div_euclid(8 * ui) - 1;
    LaneTimings {
        clock_prepare,
        clock_zero,
        clock_trail,
        high_speed_prepare,
        high_speed_zero,
        high_speed_trail,
        high_speed_exit,
        high_speed_request,
        clock_pre: between(pre_min, 63, 10, false).min(63),
        clock_post: between(post_min, 63, 10, false),
    }
}

/// The 6G DSI host, through its registers in `regs`.
#[derive(Debug)]
pub struct DsiHost<R: RegisterIo> {
    pub regs: R,
}

/// Memory the host reads command packets from: the CPU's view of it, its bus address (below
/// 4 GiB), and `write_back`, which makes the CPU's writes visible to the host.
pub struct CommandBuffer<'a> {
    pub bytes: &'a mut [u8],
    pub address: u64,
    pub write_back: &'a mut dyn FnMut(&[u8]),
}

impl core::fmt::Debug for CommandBuffer<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("CommandBuffer")
            .field("address", &self.address)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

fn lanes_enabled(lanes: u32) -> u32 {
    (LANE_0 << lanes.clamp(1, 4)) - LANE_0
}

impl<R: RegisterIo> DsiHost<R> {
    fn write(&self, register: usize, value: u32) {
        self.regs.write32(HOST_SHIFT + register, value);
    }

    fn read(&self, register: usize) -> u32 {
        self.regs.read32(HOST_SHIFT + register)
    }

    /// Resets the host with its clocks running. `pause` waits the microseconds it is given.
    pub fn reset(&self, pause: &mut dyn FnMut(u32)) {
        self.write(CONTROL, 0);
        self.write(CLOCKS, ALL_CLOCKS);
        self.write(RESET, 1);
        pause(20_000);
        self.write(RESET, 0);
    }

    /// Readies the host to send commands from memory in low power on `lanes` lanes.
    pub fn enable_commands(&self, lanes: u32) {
        self.write(COMMAND_DMA, DMA_FROM_FRAME_LOW_POWER);
        self.write(TRIGGER, TEAR_EFFECT | SOFTWARE_DMA_TRIGGER);
        let interrupts = self.read(INTERRUPTS);
        self.write(INTERRUPTS, interrupts | DMA_DONE_ENABLED | DMA_DONE);
        self.write(
            CONTROL,
            CLOCK_LANE | lanes_enabled(lanes) | COMMAND_MODE | ENABLED,
        );
    }

    /// Sends `packet` through `buffer`: whether the host finished it before `keep_waiting`
    /// gave up.
    pub fn send(
        &self,
        packet: &Packet<'_>,
        buffer: &mut CommandBuffer<'_>,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let length = PACKET_HEADER_BYTES + packet.payload.len();
        let padded = length.next_multiple_of(4);
        let Some(bytes) = buffer.bytes.get_mut(..padded) else {
            return false;
        };
        let mut flags = LAST_PACKET;
        if packet.is_long() {
            flags |= LONG_PACKET;
        }
        bytes[..PACKET_HEADER_BYTES].copy_from_slice(&[
            packet.header[0],
            packet.header[1],
            packet.data_type,
            flags,
        ]);
        bytes[PACKET_HEADER_BYTES..length].copy_from_slice(packet.payload);
        bytes[length..].fill(0xff);
        (buffer.write_back)(bytes);
        self.write(DMA_BASE, buffer.address as u32);
        self.write(DMA_LENGTH, padded as u32);
        self.write(TRIGGER_DMA, 1);
        loop {
            let interrupts = self.read(INTERRUPTS);
            if interrupts & DMA_DONE != 0 {
                self.write(INTERRUPTS, interrupts);
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Runs a panel's power-on `steps`: whether every write went out. `pause` waits the
    /// microseconds it is given.
    pub fn run(
        &self,
        steps: &[Step],
        buffer: &mut CommandBuffer<'_>,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        steps.iter().all(|step| match *step {
            Step::Write(_) | Step::GenericWrite(_) => super::mipi_dsi::packet_of(step)
                .is_some_and(|packet| self.send(&packet, buffer, keep_waiting)),
            Step::Pause(milliseconds) => {
                pause(milliseconds * 1000);
                true
            }
        })
    }

    /// Sends `timing` in video mode on `lanes` lanes, sync pulses on, no end-of-transmission
    /// packets, with the clock lane in high speed throughout and the clock lane's lead and
    /// trail `(clock_pre, clock_post)` in byte clocks.
    pub fn start_video(
        &self,
        timing: &crate::edid::Timing,
        lanes: u32,
        (clock_pre, clock_post): (u32, u32),
    ) {
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let h_start = h_total - timing.width - timing.horizontal_sync_offset;
        let v_start = v_total - timing.height - timing.vertical_sync_offset;
        let pair = |high: u32, low: u32| (high & HALF_MASK) << 16 | low & HALF_MASK;
        let writes = [
            (ACTIVE_H, pair(h_start + timing.width, h_start)),
            (ACTIVE_V, pair(v_start + timing.height, v_start)),
            (TOTAL, pair(v_total - 1, h_total - 1)),
            (ACTIVE_HSYNC, pair(timing.horizontal_sync_width, 0)),
            (ACTIVE_VSYNC_H, 0),
            (ACTIVE_VSYNC_V, pair(timing.vertical_sync_width, 0)),
            (
                VIDEO_CONFIG_0,
                PULSE_MODE_HSA_HE | BLANKING_LOW_POWER | RGB888,
            ),
            (VIDEO_CONFIG_1, 0),
            (COMMAND_DMA, DMA_FROM_FRAME_LOW_POWER),
            (TRIGGER, TEAR_EFFECT | SOFTWARE_DMA_TRIGGER),
            (CLOCK_TIMING, (clock_post & 0x3f) << 8 | clock_pre & 0x3f),
            (END_OF_TRANSMISSION, 0),
            (ERROR_MASK, ERRORS_MASKED),
            (CLOCKS, ALL_CLOCKS),
            (LANE_SWAP, 0),
        ];
        for (register, value) in writes {
            self.write(register, value);
        }
        let lane_control = self.read(LANE_CONTROL) & !HIGH_SPEED_FROM_PHY;
        self.write(LANE_CONTROL, lane_control | CLOCK_LANE_HIGH_SPEED);
        self.write(
            CONTROL,
            CLOCK_LANE | lanes_enabled(lanes) | VIDEO_MODE | ENABLED,
        );
    }
}

/// How a DSC-compressed picture is packed into DSI packets: the bytes of one slice's line
/// (its chunk), the slices across a line, and how many slices each packet carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Compression {
    pub chunk_bytes: u32,
    pub slices: u32,
    pub slices_per_packet: u32,
}

impl Compression {
    fn control(&self, data_type: u32) -> u32 {
        let total = self.chunk_bytes * self.slices;
        let packets_per_line = self.slices / self.slices_per_packet.max(1);
        (data_type & 0x3f) << 8
            | ((packets_per_line >> 1) & 0x3) << 6
            | (total % 3) << 4
            | COMPRESSION_ENABLED
    }
}

impl<R: RegisterIo> DsiHost<R> {
    /// Sends the DPU's frames in command mode on `lanes` lanes (#232): each frame a DCS
    /// `write_memory_start` and its lines as long writes, started when the DPU triggers it after
    /// the panel's tear signal; `compression` when the picture is DSC-compressed; the clock
    /// lane's lead and trail `(clock_pre, clock_post)` in byte clocks.
    pub fn start_command(
        &self,
        timing: &crate::edid::Timing,
        lanes: u32,
        (clock_pre, clock_post): (u32, u32),
        compression: Option<Compression>,
    ) {
        let word_count = match compression {
            Some(packing) => packing.chunk_bytes * packing.slices_per_packet + 1,
            None => timing.width * 3 + 1,
        };
        let writes = [
            (COMMAND_CONFIG_0, COMMAND_RGB888),
            (
                COMMAND_CONFIG_1,
                WRITE_MEMORY_START | WRITE_MEMORY_CONTINUE << 8 | INSERT_DCS_COMMAND,
            ),
            (
                STREAM_0_CONTROL,
                (word_count & 0xffff) << 16 | DCS_LONG_WRITE,
            ),
            (
                STREAM_0_TOTAL,
                (timing.height & 0xffff) << 16 | timing.width & 0xffff,
            ),
            (COMMAND_DMA, DMA_FROM_FRAME_LOW_POWER),
            (
                TRIGGER,
                TEAR_EFFECT | BLOCK_DMA_WITHIN_FRAME | SOFTWARE_DMA_TRIGGER,
            ),
            (CLOCK_TIMING, (clock_post & 0x3f) << 8 | clock_pre & 0x3f),
            (END_OF_TRANSMISSION, 0),
            (ERROR_MASK, ERRORS_MASKED),
            (CLOCKS, ALL_CLOCKS),
            (LANE_SWAP, 0),
        ];
        for (register, value) in writes {
            self.write(register, value);
        }
        let control_2 = self.read(MDP_CONTROL_2);
        self.write(MDP_CONTROL_2, control_2 | BURST_MODE);
        if let Some(packing) = compression {
            let control = self.read(COMMAND_COMPRESSION) & !0xffff;
            self.write(
                COMMAND_COMPRESSION,
                control | packing.control(DCS_LONG_WRITE),
            );
            let widths = self.read(COMMAND_COMPRESSION_2) & !0xffff;
            self.write(COMMAND_COMPRESSION_2, widths | packing.chunk_bytes & 0xffff);
        }
        let lane_control = self.read(LANE_CONTROL) & !HIGH_SPEED_FROM_PHY;
        self.write(LANE_CONTROL, lane_control | CLOCK_LANE_HIGH_SPEED);
        self.write(
            CONTROL,
            CLOCK_LANE | lanes_enabled(lanes) | COMMAND_MODE | ENABLED,
        );
    }

    /// Has the video stream carry DSC-compressed lines packed as `compression` says (#232),
    /// before [`Self::start_video`] at the compressed line's timing.
    pub fn compress_video(&self, compression: Compression) {
        let bytes_per_packet = compression.chunk_bytes * compression.slices_per_packet;
        self.write(
            VIDEO_COMPRESSION,
            (bytes_per_packet & 0xffff) << 16 | compression.control(COMPRESSED_PIXEL_STREAM),
        );
    }
}

/// The 28 nm D-PHY's register blocks: its own, its PLL's and its regulator's.
#[derive(Debug)]
pub struct Dsi28nmPhy<R: RegisterIo> {
    pub phy: R,
    pub pll: R,
    pub regulator: R,
    /// Whether it is the high-performance variant, whose PLL powers up more slowly.
    pub high_performance: bool,
}

impl<R: RegisterIo> Dsi28nmPhy<R> {
    /// Runs the PLL at `clocks`: whether it locked before `keep_waiting` gave up. `pause` waits
    /// the microseconds it is given.
    pub fn start_pll(
        &self,
        clocks: &DsiClocks,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        let Some(&(_, resistance)) = LOOP_FILTER
            .iter()
            .find(|&&(highest, _)| clocks.vco_hz <= highest)
        else {
            return false;
        };
        let fractional = clocks.vco_hz % PLL_REFERENCE_HZ != 0;
        let (reference, step) = match fractional {
            true => (1, PLL_REFERENCE_HZ / 500),
            false => (0, PLL_REFERENCE_HZ / 1000),
        };
        let multiple = clocks.vco_hz / step;
        let generated = multiple * step;
        let whole = ((multiple / 1000) & 0x3f) as u32;
        let fraction = ((multiple % 1000) << 16) / 1000;
        let (sigma_delta_0, offset) = match fractional {
            true => (0, whole.saturating_sub(1)),
            false => (SIGMA_DELTA_BYPASS | whole.saturating_sub(1), 0),
        };
        let seed = match fractional {
            true => fraction as u32,
            false => 0,
        };
        self.pll.write32(PLL_TEST, 1);
        pause(1);
        self.pll.write32(PLL_TEST, 0);
        pause(1);
        self.pll.write32(PLL_POST_DIVIDER_2, 3);
        self.pll.write32(PLL_FILTER_RESISTANCE, resistance);
        self.pll.write32(PLL_FILTER_CAPACITOR_1, 0x70);
        self.pll.write32(PLL_FILTER_CAPACITOR_2, 0x15);
        let calibration = [
            0x12,
            0x34,
            0,
            0x2b,
            0x06,
            0,
            0x30,
            0x00,
            0x60,
            0x00,
            ((generated % (256 * 1_000_000)) / 1_000_000) as u32,
            (generated / (256 * 1_000_000)) as u32,
        ];
        let writes = [
            (PLL_CHARGE_PUMP, 0x02),
            (PLL_LOCK_DETECT_2, 0x0d),
            (PLL_SIGMA_DELTA[1], offset & 0x3f),
            (PLL_SIGMA_DELTA[2], seed & 0xff),
            (PLL_SIGMA_DELTA[3], seed >> 8 & 0xff),
            (PLL_SIGMA_DELTA[4], 0),
            (PLL_REFERENCE, reference),
            (PLL_POWER_GENERATOR, 0x00),
            (PLL_LOOP_FILTER, 0x31),
            (PLL_SIGMA_DELTA[0], sigma_delta_0),
            (PLL_FUSES, 0x20),
            (PLL_POST_DIVIDER_1, clocks.byte_divider - 1),
            (PLL_POST_DIVIDER_3, clocks.pixel_divider - 1),
        ];
        for (register, value) in writes {
            self.pll.write32(register, value);
        }
        for (index, register) in PLL_CALIBRATION.into_iter().enumerate() {
            if [0, 3, 4, 6, 7, 8, 9, 10, 11].contains(&index) {
                self.pll.write32(register, calibration[index] & 0xff);
            }
        }
        pause(1000);
        if self.high_performance {
            return self.power_up_high_performance_pll(keep_waiting, pause);
        }
        self.pll.write32(PLL_CALIBRATION[1], 0x34);
        let mut global = PLL_POWERED;
        self.pll.write32(PLL_GLOBAL, global);
        pause(1);
        global |= PLL_GENERATOR_POWERED;
        self.pll.write32(PLL_GLOBAL, global);
        pause(1);
        global |= PLL_LDO_POWERED | PLL_RUNNING;
        self.pll.write32(PLL_GLOBAL, global);
        pause(1);
        self.pll.write32(PLL_LOCK_DETECT_2, 0x04);
        pause(1);
        self.pll.write32(PLL_LOCK_DETECT_2, 0x05);
        pause(512);
        loop {
            if self.pll.read32(PLL_STATUS) & PLL_READY != 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            pause(50);
        }
    }

    fn power_up_high_performance_pll(
        &self,
        keep_waiting: &mut dyn FnMut() -> bool,
        pause: &mut dyn FnMut(u32),
    ) -> bool {
        for _ in 0..2 {
            let mut global = PLL_POWERED;
            self.pll.write32(PLL_GLOBAL, global);
            pause(1);
            global |= PLL_GENERATOR_POWERED;
            self.pll.write32(PLL_GLOBAL, global);
            pause(200);
            global |= PLL_LDO_POWERED;
            self.pll.write32(PLL_GLOBAL, global);
            pause(500);
            global |= PLL_RUNNING;
            self.pll.write32(PLL_GLOBAL, global);
            pause(600);
            self.pll.write32(PLL_LOCK_DETECT_2, 0x0c);
            pause(100);
            self.pll.write32(PLL_LOCK_DETECT_2, 0x0d);
            for _ in 0..5 {
                if self.pll.read32(PLL_STATUS) & PLL_READY != 0 {
                    return true;
                }
                pause(100);
            }
            if !keep_waiting() {
                return false;
            }
            self.pll.write32(PLL_TEST, 1);
            pause(1);
            self.pll.write32(PLL_TEST, 0);
            pause(1);
        }
        false
    }

    /// Powers the PHY's regulator in LDO mode and its lanes up at `timings`.
    pub fn enable(&self, timings: &LaneTimings) {
        self.phy.write32(STRENGTH_0, 0xff);
        let regulator = [0x0, 0x1, 0x1, 0, 0x20, 0x7];
        self.regulator.write32(REGULATOR_CONTROLS[0], 0);
        self.regulator.write32(REGULATOR_CALIBRATION, 0);
        for (register, value) in REGULATOR_CONTROLS.into_iter().zip(regulator).skip(1) {
            self.regulator.write32(register, value);
        }
        let ldo = match self.high_performance {
            true => 0x0d,
            false => 0x05,
        };
        self.phy.write32(LDO_CONTROL, ldo);
        let timing_values = [
            timings.clock_zero & 0xff,
            timings.clock_trail,
            timings.clock_prepare,
            u32::from(timings.clock_zero & 0x100 != 0),
            timings.high_speed_exit,
            timings.high_speed_zero,
            timings.high_speed_prepare,
            timings.high_speed_trail,
            timings.high_speed_request,
            3,
            4,
            0,
        ];
        for (index, value) in timing_values.into_iter().enumerate() {
            self.phy.write32(TIMING + 4 * index, value);
        }
        self.phy.write32(PHY_CONTROL_1, 0x00);
        self.phy.write32(PHY_CONTROL_0, 0x5f);
        self.phy.write32(STRENGTH_1, 0x6);
        for lane in 0..4 {
            let base = lane * LANE_STRIDE;
            for register in LANE_CONFIGS {
                self.phy.write32(base + register, 0);
            }
            self.phy.write32(base + LANE_TEST_DATAPATH, 0);
            self.phy.write32(base + LANE_DEBUG, 0);
            self.phy.write32(base + LANE_STRENGTH_0, 0x1);
            self.phy.write32(base + LANE_STRENGTH_1, 0x97);
        }
        self.phy.write32(CLOCK_LANE_CONFIG_4, 0);
        self.phy.write32(CLOCK_LANE_CONFIG_1, 0xc0);
        self.phy.write32(CLOCK_LANE_STRENGTH_0, 0x1);
        self.phy.write32(CLOCK_LANE_STRENGTH_1, 0xbb);
        self.phy.write32(PHY_CONTROL_0, 0x5f);
        let test = self.phy.read32(GLOBAL_TEST);
        self.phy.write32(GLOBAL_TEST, test | HIGH_SPEED_BIT_CLOCK);
    }

    /// Clocks the lanes from the partner PHY's PLL rather than its own, as the second PHY of a
    /// panel bonded to both DSI hosts does once enabled.
    pub fn use_partner_clock(&self) {
        let test = self.phy.read32(GLOBAL_TEST);
        self.phy.write32(GLOBAL_TEST, test & !HIGH_SPEED_BIT_CLOCK);
    }
}

/// The MSM8916's global clock controller, through its registers in `regs`.
#[derive(Debug)]
pub struct Msm8916DisplayClocks<R: RegisterIo> {
    pub regs: R,
}

impl<R: RegisterIo> Msm8916DisplayClocks<R> {
    fn root(
        &self,
        root: usize,
        configuration: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        self.regs.write32(root + ROOT_CONFIGURATION, configuration);
        let command = self.regs.read32(root);
        self.regs.write32(root, command | ROOT_UPDATE);
        loop {
            if self.regs.read32(root) & ROOT_UPDATE == 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Runs the 19.2 MHz vsync clock that paces a command-mode panel's tear check.
    pub fn start_vsync(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        if !self.root(VSYNC_ROOT, ESCAPE_FROM_CRYSTAL, keep_waiting) {
            return false;
        }
        let value = self.regs.read32(VSYNC_BRANCH);
        self.regs.write32(VSYNC_BRANCH, value | BRANCH_ENABLED);
        loop {
            if self.regs.read32(VSYNC_BRANCH) & CLOCK_OFF == 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Takes the byte and pixel clocks from the running DSI PLL, the escape clock from the
    /// crystal, and switches the display's branch clocks on.
    pub fn start(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let roots = self.root(BYTE_ROOT, FROM_DSI_PLL, keep_waiting)
            && self.root(PIXEL_ROOT, FROM_DSI_PLL, keep_waiting)
            && self.root(ESCAPE_ROOT, ESCAPE_FROM_CRYSTAL, keep_waiting);
        roots
            && BRANCHES.into_iter().all(|branch| {
                let value = self.regs.read32(branch);
                self.regs.write32(branch, value | BRANCH_ENABLED);
                loop {
                    if self.regs.read32(branch) & CLOCK_OFF == 0 {
                        break true;
                    }
                    if !keep_waiting() {
                        break false;
                    }
                    core::hint::spin_loop();
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_720p_mode_on_four_lanes_runs_the_pll_at_a_whole_multiple_of_the_bit_rate() {
        let clocks = dsi_clocks(74_250, 4).unwrap();
        assert_eq!(clocks.bit_hz, 445_500_000);
        assert_eq!(clocks.byte_divider, 1);
        assert_eq!(clocks.vco_hz, 445_500_000);
        assert_eq!(clocks.pixel_divider, 6);
        assert!(dsi_clocks(200_000, 1).is_none());
    }

    #[test]
    fn lane_timings_meet_the_d_phy_minimums() {
        let timings = lane_timings(445_500_000);
        let ui_ps = 1_000_000_000_000u64 / 445_500_000;
        assert!(u64::from(timings.clock_prepare + 2) * ui_ps >= 38_000);
        assert!(u64::from(timings.high_speed_exit + 2) * ui_ps >= 100_000);
        assert_eq!(timings.clock_prepare % 2, 0);
        assert!(timings.clock_pre <= 63);
    }

    #[test]
    fn video_mode_enables_the_lanes_the_mode_uses_above_the_moved_registers() {
        let host = DsiHost {
            regs: FakeRegs::default(),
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
        let timings = lane_timings(445_500_000);
        host.start_video(&timing, 4, (timings.clock_pre, timings.clock_post));
        let writes = host.regs.writes();
        assert!(writes.contains(&(4 + TOTAL, 749 << 16 | 1649)));
        assert!(writes.contains(&(4 + ACTIVE_H, 1540 << 16 | 260)));
        assert_eq!(
            writes.last(),
            Some(&(4 + CONTROL, CLOCK_LANE | 0xf << 4 | VIDEO_MODE | ENABLED))
        );
    }

    #[test]
    fn a_dcs_write_goes_out_as_a_last_short_packet_padded_to_a_word() {
        let host = DsiHost {
            regs: FakeRegs::default(),
        };
        host.regs.script_reads(4 + INTERRUPTS, &[DMA_DONE]);
        let mut memory = [0u8; 16];
        let mut written = 0;
        let mut write_back = |bytes: &[u8]| written = bytes.len();
        let mut buffer = CommandBuffer {
            bytes: &mut memory,
            address: 0x8000_0000,
            write_back: &mut write_back,
        };
        let packet = super::super::mipi_dsi::dcs_write(&[0x29]).unwrap();
        assert!(host.send(&packet, &mut buffer, &mut || false));
        assert_eq!(&memory[..4], &[0x29, 0, 0x05, LAST_PACKET]);
        assert_eq!(written, 4);
        let writes = host.regs.writes();
        assert!(writes.contains(&(4 + DMA_BASE, 0x8000_0000)));
        assert!(writes.contains(&(4 + DMA_LENGTH, 4)));
        assert!(writes.contains(&(4 + TRIGGER_DMA, 1)));
    }
}
