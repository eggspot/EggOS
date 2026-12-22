//! Qualcomm's DisplayPort controller beside the DPU (#199), as on the SC7280, SC8280XP and the
//! Snapdragon X: its AHB, AUX, link and pixel register blocks. The AUX engine takes a four-byte
//! request header and up to sixteen data bytes in its FIFO and raises `AUX_XFER_DONE`, or an
//! error bit, in the AHB interrupt status; a read's bytes come back from the same FIFO. The
//! link side sends the training patterns, then the stream: lane count, bit depth and timing,
//! the stream's M/N against the link clock (MVID/NVID), and the transfer units that pace the
//! pixels into each lane's symbols.

use crate::display_port::{Drive, Link};
use crate::io::RegisterIo;

/// The device tree `compatible` strings of the controllers this driver knows.
pub const COMPATIBLE: [&[u8]; 9] = [
    b"qcom,sdm845-dp",
    b"qcom,sc7180-dp",
    b"qcom,sm8250-dp",
    b"qcom,sm8350-dp",
    b"qcom,sc7280-edp",
    b"qcom,sc7280-dp",
    b"qcom,sc8280xp-edp",
    b"qcom,sc8280xp-dp",
    b"qcom,x1e80100-dp",
];

/// Where a controller whose device tree node gives one register range keeps its AHB, AUX,
/// link and pixel blocks: offset and length within that range.
pub const SINGLE_RANGE_BLOCKS: [(u64, u64); 4] = [
    (0x0000, 0x200),
    (0x0200, 0x200),
    (0x0400, 0x600),
    (0x1000, 0x400),
];

const HPD_CONTROL: usize = 0x00;
const HPD_ENABLED: u32 = 1 << 0;
const HPD_STATUS: usize = 0x04;
const SINK_CONNECTED: u32 = 1 << 30;
const HPD_REFERENCE_TIMER: usize = 0x18;
const REFERENCE_TIMER_ENABLED: u32 = 1 << 16;

const HARDWARE_VERSION: usize = 0x00;
const VERSION_1_2: u32 = 0x1002_0000;
const INTERRUPT_STATUS: usize = 0x20;
const AUX_DONE: u32 = 1 << 3;
const AUX_FAILURES: u32 = 1 << 6 | 1 << 9 | 1 << 12 | 1 << 15 | 1 << 18 | 1 << 21 | 1 << 27;
const AUX_STATUS_BITS: u32 = AUX_DONE | AUX_FAILURES | 1 << 24;
const ACKNOWLEDGE_SHIFT: u32 = 1;
const UNMASK_SHIFT: u32 = 2;

const AUX_CONTROL: usize = 0x30;
const AUX_ENABLED: u32 = 1 << 0;
const AUX_DATA: usize = 0x34;
const DATA_READ: u32 = 1 << 0;
const DATA_SHIFT: u32 = 8;
const DATA_INDEX_WRITE: u32 = 1 << 31;
const AUX_TRANSACTION: usize = 0x38;
const TRANSACTION_I2C: u32 = 1 << 8;
const TRANSACTION_GO: u32 = 1 << 9;
const AUX_TIMEOUT: usize = 0x3c;
const AUX_LIMITS: usize = 0x40;
const AUX_PHY_INTERRUPT_CLEAR: usize = 0x4c;
const AUX_PHY_INTERRUPT_STATUS: usize = 0xbc;
const AUX_CHUNK: usize = 16;
const EDID_ADDRESS: u32 = 0x50;

const MAINLINK_CONTROL: usize = 0x00;
const MAINLINK_ENABLED: u32 = 1 << 0;
const MAINLINK_RESET: u32 = 1 << 1;
const FRAME_BOUNDARY: u32 = 1 << 25;
const FLUSH_ON_PERIPHERAL: u32 = 3 << 23;
const FLUSH_ON_SDP: u32 = 1 << 23;
const STATE_CONTROL: usize = 0x04;
const SEND_VIDEO: u32 = 1 << 7;
const PUSH_IDLE: u32 = 1 << 8;
const CONFIGURATION: usize = 0x08;
const SYNCHRONOUS_CLOCK: u32 = 1 << 0;
const STATIC_MN: u32 = 1 << 1;
const PROGRESSIVE: u32 = 1 << 2;
const LANES_SHIFT: u32 = 4;
const EIGHT_BITS_A_COMPONENT: u32 = 1 << 8;
const LINK_CLOCK_DIVIDER_2: u32 = 2 << 13;
const SOFTWARE_MVID: usize = 0x10;
const SOFTWARE_NVID: usize = 0x18;
const TOTALS: usize = 0x1c;
const STARTS_FROM_SYNC: usize = 0x20;
const SYNC_WIDTHS_POLARITIES: usize = 0x24;
const ACTIVE: usize = 0x28;
const MISC: usize = 0x2c;
const MISC_BIT_DEPTH: u32 = 0x7 << 5;
const MISC_SYNCHRONOUS: u32 = 1 << 0;
const VALID_BOUNDARY: usize = 0x30;
const VALID_BOUNDARY_2: usize = 0x34;
const LANE_MAPPING: usize = 0x38;
const IDENTITY_LANES: u32 = 3 << 6 | 2 << 4 | 1 << 2;
const MAINLINK_READY: usize = 0x40;
const READY_FOR_VIDEO: u32 = 1 << 0;
const TRAINING_READY_SHIFT: u32 = 3;
const TRANSFER_UNIT: usize = 0x4c;

const INTERFACE_CONFIG: usize = 0x14;
const WIDE_BUS: u32 = 1 << 4;
const COMPRESSION_DTO: usize = 0x7c;

const FIXED_NVID: u64 = 0x8000;
const FRACTION_LIMIT: u64 = 0xffff;

/// Why an AUX transaction failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuxError {
    TimedOut,
    Refused,
}

/// The controller's register blocks, in the device tree's order.
#[derive(Debug)]
pub struct QualcommDp<R: RegisterIo> {
    pub ahb: R,
    pub aux: R,
    pub link: R,
    pub pixel: R,
}

/// The transfer-unit pacing of one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferUnit {
    pub size: u32,
    pub valid_symbols: u32,
    pub delay_start: u32,
}

fn ceiling(numerator: u128, denominator: u128) -> u128 {
    numerator.div_ceil(denominator)
}

/// The transfer unit for a `pixel_khz` stream of 24-bit pixels, `width` pixels a line, on
/// `lanes` lanes of a `link_khz` symbol clock.
pub fn transfer_unit(pixel_khz: u32, width: u32, link_khz: u32, lanes: u32) -> TransferUnit {
    let ratio_numerator = u128::from(pixel_khz) * 3;
    let ratio_denominator = u128::from(lanes) * u128::from(link_khz);
    let (ratio_numerator, ratio_denominator) = match ratio_numerator >= ratio_denominator {
        true => (1, 1),
        false => (ratio_numerator, ratio_denominator),
    };
    let size = (32u32..=64)
        .min_by_key(|&size| {
            let scaled = ratio_numerator * u128::from(size);
            ceiling(scaled, ratio_denominator) * ratio_denominator - scaled
        })
        .unwrap_or(64);
    let scaled = ratio_numerator * u128::from(size);
    let valid = ceiling(scaled, ratio_denominator);
    let line_bytes = u128::from(width) * 3;
    let units = line_bytes / valid;
    let shortfall = valid * ratio_denominator - scaled;
    let extra_bytes = ceiling((units + 1) * shortfall, ratio_denominator);
    let extra_pixel_clocks = ceiling(extra_bytes * 8, 24);
    let extra_link_clocks = ceiling(
        extra_pixel_clocks * u128::from(link_khz),
        u128::from(pixel_khz.max(1)),
    );
    let buffer_margin = ceiling(4 * u128::from(link_khz), u128::from(pixel_khz.max(1)));
    let filler = u128::from(size) - valid;
    TransferUnit {
        size,
        valid_symbols: valid as u32,
        delay_start: (extra_link_clocks + filler + buffer_margin) as u32,
    }
}

/// The best fraction `numerator / denominator` with both terms at most `limit`, by continued
/// fractions: `(numerator, denominator)`.
pub fn best_fraction(value: u64, divisor: u64, limit: u64) -> (u64, u64) {
    let (mut previous, mut current) = ((0u64, 1u64), (1u64, 0u64));
    let (mut value, mut divisor) = (value, divisor);
    while divisor != 0 {
        let whole = value / divisor;
        let next = (
            whole.saturating_mul(current.0).saturating_add(previous.0),
            whole.saturating_mul(current.1).saturating_add(previous.1),
        );
        if next.0 > limit || next.1 > limit {
            break;
        }
        previous = current;
        current = next;
        (value, divisor) = (divisor, value - whole * divisor);
    }
    match current.1 {
        0 => (limit.min(1), 1),
        _ => current,
    }
}

/// The stream's MVID and NVID for a `pixel_khz` stream on a `link_khz` symbol clock.
pub fn stream_m_n(pixel_khz: u32, link_khz: u32) -> (u32, u32) {
    let pixel_divider: u64 = match link_khz {
        810_000 => 6,
        540_000 => 4,
        _ => 2,
    };
    let clock_input = u64::from(link_khz) * 10 / pixel_divider;
    let (m, n) = best_fraction(u64::from(pixel_khz), clock_input, FRACTION_LIMIT);
    let mut mvid = m * 5;
    let mut nvid = n;
    if nvid < FIXED_NVID {
        let scale = FIXED_NVID / nvid.max(1);
        mvid *= scale;
        nvid *= scale;
    }
    match link_khz {
        540_000 => nvid *= 2,
        810_000 => nvid *= 3,
        _ => {}
    }
    (mvid as u32, nvid as u32)
}

impl<R: RegisterIo> QualcommDp<R> {
    /// Switches the controller's hot-plug detection on, so [`Self::sink_connected`] follows
    /// the connector's HPD line.
    pub fn enable_hot_plug(&self) {
        let timer = self.aux.read32(HPD_REFERENCE_TIMER);
        self.aux
            .write32(HPD_REFERENCE_TIMER, timer | REFERENCE_TIMER_ENABLED);
        self.aux.write32(HPD_CONTROL, HPD_ENABLED);
    }

    /// Whether the connector's HPD line reports a sink, once hot-plug detection runs.
    pub fn sink_connected(&self) -> bool {
        self.aux.read32(HPD_STATUS) & SINK_CONNECTED != 0
    }

    /// Switches the AUX engine on with its longest timeout.
    pub fn enable_aux(&self) {
        self.aux.write32(AUX_TIMEOUT, 0xffff);
        self.aux.write32(AUX_LIMITS, 0xffff);
        let control = self.aux.read32(AUX_CONTROL);
        self.aux.write32(AUX_CONTROL, control | AUX_ENABLED);
    }

    fn wait_aux(&self, keep_waiting: &mut dyn FnMut() -> bool) -> Result<(), AuxError> {
        loop {
            let status = self.ahb.read32(INTERRUPT_STATUS);
            let raised = status & AUX_STATUS_BITS;
            if raised != 0 {
                self.ahb.write32(
                    INTERRUPT_STATUS,
                    raised << ACKNOWLEDGE_SHIFT | AUX_STATUS_BITS << UNMASK_SHIFT,
                );
                return match raised & AUX_FAILURES {
                    0 => Ok(()),
                    _ => Err(AuxError::Refused),
                };
            }
            if !keep_waiting() {
                return Err(AuxError::TimedOut);
            }
            core::hint::spin_loop();
        }
    }

    fn transaction(
        &self,
        i2c: bool,
        address: u32,
        bytes: &mut [u8],
        read: bool,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), AuxError> {
        let length = bytes.len().clamp(1, AUX_CHUNK);
        let mut header = [
            address >> 16 & 0xf,
            address >> 8 & 0xff,
            address & 0xff,
            length as u32 - 1,
        ];
        if read {
            header[0] |= 1 << 4;
        }
        self.aux.write32(AUX_TRANSACTION, 0);
        self.aux.read32(AUX_PHY_INTERRUPT_STATUS);
        for value in [0x1f, 0x9f, 0] {
            self.aux.write32(AUX_PHY_INTERRUPT_CLEAR, value);
        }
        let payload = match read {
            true => &[][..],
            false => &bytes[..length],
        };
        let words = header
            .into_iter()
            .chain(payload.iter().map(|&byte| u32::from(byte)));
        for (index, byte) in words.enumerate() {
            let mut word = (byte & 0xff) << DATA_SHIFT;
            if index == 0 {
                word |= DATA_INDEX_WRITE;
            }
            self.aux.write32(AUX_DATA, word);
        }
        let mut transaction = TRANSACTION_GO;
        if i2c {
            transaction |= TRANSACTION_I2C;
        }
        self.aux.write32(AUX_TRANSACTION, transaction);
        self.wait_aux(keep_waiting)?;
        if read {
            let pending = self.aux.read32(AUX_TRANSACTION) & !TRANSACTION_GO;
            self.aux.write32(AUX_TRANSACTION, pending);
            self.aux.write32(AUX_DATA, DATA_INDEX_WRITE | DATA_READ);
            self.aux.read32(AUX_DATA);
            for byte in bytes.iter_mut().take(length) {
                *byte = (self.aux.read32(AUX_DATA) >> DATA_SHIFT) as u8;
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
    ) -> Result<(), AuxError> {
        for (index, chunk) in out.chunks_mut(AUX_CHUNK).enumerate() {
            let at = address + (index * AUX_CHUNK) as u32;
            self.transaction(false, at, chunk, true, keep_waiting)?;
        }
        Ok(())
    }

    /// Writes `bytes` to the sink's DPCD at `address`, sixteen bytes at a time.
    pub fn write_dpcd(
        &self,
        address: u32,
        bytes: &[u8],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), AuxError> {
        let mut chunk = [0u8; AUX_CHUNK];
        for (index, part) in bytes.chunks(AUX_CHUNK).enumerate() {
            chunk[..part.len()].copy_from_slice(part);
            let at = address + (index * AUX_CHUNK) as u32;
            self.transaction(false, at, &mut chunk[..part.len()], false, keep_waiting)?;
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
    ) -> Result<(), AuxError> {
        for (index, chunk) in out.chunks_mut(AUX_CHUNK).enumerate() {
            let mut offset =
                [(usize::from(block) * crate::edid::BLOCK_BYTES + index * AUX_CHUNK) as u8];
            self.transaction(true, EDID_ADDRESS, &mut offset, false, keep_waiting)?;
            self.transaction(true, EDID_ADDRESS, chunk, true, keep_waiting)?;
        }
        Ok(())
    }

    /// Sends training pattern `pattern` (1 to 4) until the controller reports it on the
    /// lanes, or the stream again with 0: whether the controller followed.
    pub fn send_pattern(&self, pattern: u8, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        if pattern == 0 {
            self.link.write32(STATE_CONTROL, 0);
            return true;
        }
        let bit = 1u32 << (pattern - 1);
        self.link.write32(STATE_CONTROL, bit);
        loop {
            if self.link.read32(MAINLINK_READY) & bit << TRAINING_READY_SHIFT != 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Readies the main link for `lanes` lanes and the stream at `timing` on a `link_khz`
    /// symbol clock: lane mapping, main link reset and enable, flush mode, configuration,
    /// bit depth, timing, M/N and transfer units.
    pub fn configure_stream(&self, timing: &crate::edid::Timing, lanes: u32, link_khz: u32) {
        self.link.write32(LANE_MAPPING, IDENTITY_LANES);
        let control = self.link.read32(MAINLINK_CONTROL) & !(MAINLINK_RESET | MAINLINK_ENABLED);
        self.link.write32(MAINLINK_CONTROL, control);
        self.link
            .write32(MAINLINK_CONTROL, control | MAINLINK_RESET);
        self.link.write32(MAINLINK_CONTROL, control);
        let flush = match self.ahb.read32(HARDWARE_VERSION) >= VERSION_1_2 {
            true => FLUSH_ON_PERIPHERAL,
            false => FLUSH_ON_SDP,
        };
        self.link.write32(
            MAINLINK_CONTROL,
            control | MAINLINK_ENABLED | FRAME_BOUNDARY | flush,
        );
        self.link.write32(
            CONFIGURATION,
            LINK_CLOCK_DIVIDER_2
                | EIGHT_BITS_A_COMPONENT
                | (lanes - 1) << LANES_SHIFT
                | PROGRESSIVE
                | STATIC_MN
                | SYNCHRONOUS_CLOCK,
        );
        let misc = self.link.read32(MISC) & !MISC_BIT_DEPTH;
        self.link.write32(MISC, misc | 1 << 5 | MISC_SYNCHRONOUS);
        let h_total = timing.width + timing.horizontal_blank;
        let v_total = timing.height + timing.vertical_blank;
        let h_start = h_total - timing.width - timing.horizontal_sync_offset;
        let v_start = v_total - timing.height - timing.vertical_sync_offset;
        let mut widths = timing.vertical_sync_width << 16 | timing.horizontal_sync_width;
        if !timing.horizontal_sync_positive {
            widths |= 1 << 15;
        }
        if !timing.vertical_sync_positive {
            widths |= 1 << 31;
        }
        self.link.write32(TOTALS, v_total << 16 | h_total);
        self.link.write32(STARTS_FROM_SYNC, v_start << 16 | h_start);
        self.link.write32(SYNC_WIDTHS_POLARITIES, widths);
        self.link
            .write32(ACTIVE, timing.height << 16 | timing.width);
        let interface = self.pixel.read32(INTERFACE_CONFIG) & !WIDE_BUS;
        self.pixel.write32(INTERFACE_CONFIG, interface);
        let (mvid, nvid) = stream_m_n(timing.clock_khz, link_khz);
        self.link.write32(SOFTWARE_MVID, mvid);
        self.link.write32(SOFTWARE_NVID, nvid);
        self.pixel.write32(COMPRESSION_DTO, 0);
        let unit = transfer_unit(timing.clock_khz, timing.width, link_khz, lanes);
        self.link
            .write32(VALID_BOUNDARY, unit.delay_start << 16 | unit.valid_symbols);
        self.link.write32(TRANSFER_UNIT, unit.size - 1);
        self.link.write32(VALID_BOUNDARY_2, 0);
    }

    /// Sends the idle pattern in place of the stream from the next frame on.
    pub fn push_idle(&self) {
        self.link.write32(STATE_CONTROL, PUSH_IDLE);
    }

    /// Switches the main link off, nothing sent on it.
    pub fn stop_link(&self) {
        self.link.write32(STATE_CONTROL, 0);
        let control = self.link.read32(MAINLINK_CONTROL);
        self.link
            .write32(MAINLINK_CONTROL, control & !MAINLINK_ENABLED);
    }

    /// Starts the stream after training: whether the controller reported the link ready for
    /// video before `keep_waiting` gave up.
    pub fn send_video(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        self.link.write32(STATE_CONTROL, SEND_VIDEO);
        loop {
            if self.link.read32(MAINLINK_READY) & READY_FOR_VIDEO != 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }
}

/// A link to train: the controller's patterns and AUX channel, and the PHY's drive through
/// `set_drive`.
pub struct TrainingLink<'a, R: RegisterIo> {
    pub dp: &'a QualcommDp<R>,
    pub set_drive: &'a mut dyn FnMut(Drive),
    pub pause: &'a mut dyn FnMut(u32),
    pub keep_waiting: &'a mut dyn FnMut() -> bool,
}

impl<R: RegisterIo> core::fmt::Debug for TrainingLink<'_, R> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("TrainingLink")
    }
}

impl<R: RegisterIo> Link for TrainingLink<'_, R> {
    fn send_pattern(&mut self, pattern: u8) {
        self.dp.send_pattern(pattern, &mut *self.keep_waiting);
    }

    fn set_drive(&mut self, drive: Drive) {
        (self.set_drive)(drive);
    }

    fn pause(&mut self, microseconds: u32) {
        (self.pause)(microseconds);
    }

    fn read(&mut self, address: u32, out: &mut [u8]) -> bool {
        self.dp
            .read_dpcd(address, out, &mut *self.keep_waiting)
            .is_ok()
    }

    fn write(&mut self, address: u32, bytes: &[u8]) -> bool {
        self.dp
            .write_dpcd(address, bytes, &mut *self.keep_waiting)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    fn controller() -> QualcommDp<FakeRegs> {
        QualcommDp {
            ahb: FakeRegs::default(),
            aux: FakeRegs::default(),
            link: FakeRegs::default(),
            pixel: FakeRegs::default(),
        }
    }

    #[test]
    fn a_dpcd_read_sends_the_header_then_reads_the_fifo_past_its_first_word() {
        let dp = controller();
        dp.ahb.script_reads(INTERRUPT_STATUS, &[AUX_DONE]);
        dp.aux.script_reads(AUX_DATA, &[0, 0x12 << 8, 0x84 << 8]);
        let mut caps = [0u8; 2];
        dp.read_dpcd(0x001, &mut caps, &mut || false).unwrap();
        assert_eq!(caps, [0x12, 0x84]);
        let writes = dp.aux.writes();
        assert!(writes.contains(&(AUX_DATA, 1 << 4 << 8 | DATA_INDEX_WRITE)));
        assert!(writes.contains(&(AUX_DATA, 1 << 8)));
        assert!(writes.contains(&(AUX_TRANSACTION, TRANSACTION_GO)));
        dp.ahb.script_reads(INTERRUPT_STATUS, &[1 << 12]);
        assert_eq!(
            dp.write_dpcd(0x100, &[0x14], &mut || false),
            Err(AuxError::Refused)
        );
    }

    #[test]
    fn hbr2_m_n_and_the_transfer_unit_of_a_2880_wide_panel() {
        let (mvid, nvid) = stream_m_n(347_710, 540_000);
        let link_input = 540_000u64 * 10 / 4;
        let reached = u64::from(mvid) * link_input * 2 / (5 * u64::from(nvid));
        assert!(reached.abs_diff(347_710) < 10);
        let unit = transfer_unit(347_710, 2880, 540_000, 4);
        assert!((32..=64).contains(&unit.size));
        let needed = 347_710.0 * 3.0 / (4.0 * 540_000.0) * f64::from(unit.size);
        assert!(f64::from(unit.valid_symbols) >= needed);
        assert!(f64::from(unit.valid_symbols) < needed + 1.0);
        assert!(unit.delay_start > unit.size - unit.valid_symbols);
    }

    #[test]
    fn hot_plug_detection_starts_its_timer_and_reports_a_connected_sink() {
        let dp = controller();
        dp.enable_hot_plug();
        let writes = dp.aux.writes();
        assert!(writes.contains(&(HPD_REFERENCE_TIMER, REFERENCE_TIMER_ENABLED)));
        assert!(writes.contains(&(HPD_CONTROL, HPD_ENABLED)));
        assert!(!dp.sink_connected());
        dp.aux.script_reads(HPD_STATUS, &[SINK_CONNECTED | 1 << 29]);
        assert!(dp.sink_connected());
    }

    #[test]
    fn a_link_stops_sending_before_it_is_switched_off() {
        let dp = controller();
        dp.link
            .script_reads(MAINLINK_CONTROL, &[MAINLINK_ENABLED | FRAME_BOUNDARY]);
        dp.push_idle();
        dp.stop_link();
        assert_eq!(
            dp.link.writes(),
            vec![
                (STATE_CONTROL, PUSH_IDLE),
                (STATE_CONTROL, 0),
                (MAINLINK_CONTROL, FRAME_BOUNDARY),
            ]
        );
    }

    #[test]
    fn continued_fractions_keep_both_terms_within_the_limit() {
        assert_eq!(best_fraction(3, 4, 100), (3, 4));
        let (m, n) = best_fraction(314_159, 100_000, 1000);
        assert!(m <= 1000 && n <= 1000);
        assert!((m as f64 / n as f64 - 3.14159).abs() < 1e-4);
    }
}
