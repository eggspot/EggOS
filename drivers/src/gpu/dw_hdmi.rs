//! Synopsys DesignWare's HDMI transmitter (#197), the HDMI encoder of Rockchip's RK3399 and
//! RK3568 and Allwinner's H3, H5, A64 and H6: its DDC master reads the sink's EDID; a mode is
//! its frame composer's timings, its video sampler taking 8-bit RGB and its packetizer passing
//! it through, its clocks on and the colour converter bypassed, then the PHY. Rockchip's PHY is
//! the controller's own "gen2" 3D TX PHY, programmed through the controller's PHY I2C master
//! with Rockchip's MPLL, current and termination tables by pixel clock; Allwinner's sits in a
//! register block of its own, which its driver sets. Every register is a byte, four bytes apart
//! where the SoC maps them on words. Places, fields and tables are from Linux's
//! `drivers/gpu/drm/bridge/synopsys/dw-hdmi.c`, `dw-hdmi.h` and
//! `drivers/gpu/drm/rockchip/dw_hdmi-rockchip.c`, read to learn.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the controllers this driver knows.
pub const ROCKCHIP_COMPATIBLE: [&[u8]; 2] =
    [b"rockchip,rk3399-dw-hdmi", b"rockchip,rk3568-dw-hdmi"];

/// The device tree `compatible` string every Allwinner H3, H5 and A64 transmitter carries.
pub const ALLWINNER_COMPATIBLE: &[u8] = b"allwinner,sun8i-a83t-dw-hdmi";

const IH_I2CM_STAT0: usize = 0x0105;
const IH_I2CMPHY_STAT0: usize = 0x0108;
const IH_MUTE_I2CM_STAT0: usize = 0x0185;
const TX_INVID0: usize = 0x0200;
const TX_INSTUFFING: usize = 0x0201;
const TX_STUFFED_DATA: core::ops::RangeInclusive<usize> = 0x0202..=0x0207;
const VP_PR_CD: usize = 0x0801;
const VP_STUFF: usize = 0x0802;
const VP_REMAP: usize = 0x0803;
const VP_CONF: usize = 0x0804;
const FC_INVIDCONF: usize = 0x1000;
const FC_INHACTV0: usize = 0x1001;
const FC_INHBLANK0: usize = 0x1003;
const FC_INVACTV0: usize = 0x1005;
const FC_INVBLANK: usize = 0x1007;
const FC_HSYNCINDELAY0: usize = 0x1008;
const FC_HSYNCINWIDTH0: usize = 0x100a;
const FC_VSYNCINDELAY: usize = 0x100c;
const FC_VSYNCINWIDTH: usize = 0x100d;
const FC_CTRLDUR: usize = 0x1011;
const FC_EXCTRLDUR: usize = 0x1012;
const FC_EXCTRLSPAC: usize = 0x1013;
const FC_PREAMBLES: [(usize, u8); 3] = [(0x1014, 0x0b), (0x1015, 0x16), (0x1016, 0x21)];
const FC_DATAUTO3: usize = 0x10b7;
const PHY_CONF0: usize = 0x3000;
const PHY_TST0: usize = 0x3001;
const PHY_STAT0: usize = 0x3004;
const HOT_PLUGGED: u8 = 1 << 1;
const PHY_I2CM_SLAVE: usize = 0x3020;
const PHY_I2CM_ADDRESS: usize = 0x3021;
const PHY_I2CM_DATAO_1: usize = 0x3022;
const PHY_I2CM_DATAO_0: usize = 0x3023;
const PHY_I2CM_OPERATION: usize = 0x3026;
const MC_CLKDIS: usize = 0x4001;
const MC_SOFTWARE_RESETS: usize = 0x4002;
const TMDS_RESET_REQUEST: u8 = 0x02;
const FC_SCRAMBLER: usize = 0x10e1;
const MC_FLOWCTRL: usize = 0x4004;
const MC_PHYRSTZ: usize = 0x4005;
const MC_HEACPHY_RST: usize = 0x4007;
const I2CM_SLAVE: usize = 0x7e00;
const I2CM_ADDRESS: usize = 0x7e01;
const I2CM_DATAO: usize = 0x7e02;
const I2CM_DATAI: usize = 0x7e03;
const I2CM_OPERATION: usize = 0x7e04;
const I2CM_INT: usize = 0x7e05;
const I2CM_CTLINT: usize = 0x7e06;
const I2CM_DIV: usize = 0x7e07;
const I2CM_SEGADDR: usize = 0x7e08;
const I2CM_SOFTRSTZ: usize = 0x7e09;
const I2CM_SEGPTR: usize = 0x7e0a;

const HSYNC_HIGH: u8 = 0x20;
const VSYNC_HIGH: u8 = 0x40;
const DATA_ENABLE_HIGH: u8 = 0x10;
const HDMI_MODE: u8 = 0x08;
const HDCP_KEEPOUT: u8 = 0x80;
const RGB_8_BITS: u8 = 0x01;
const STUFF_ALL_CHANNELS: u8 = 0x07;
const COLOR_DEPTH_24: u8 = 4 << 4;
const VP_STUFF_BYPASS: u8 = 0x01 | 0x02 | 0x04 | 1 << 5;
const VP_CONF_BYPASS: u8 = 0x40 | 0x04 | 0x03;
const GCP_AUTO: u8 = 0x04;
const CLOCKS_OFF_BUT_PIXEL_AND_TMDS: u8 = 0x40 | 0x10 | 0x08 | 0x04;
const CSC_BYPASS: u8 = 0x00;
const TXPWRON: u8 = 1 << 3;
const PDDQ: u8 = 1 << 4;
const SVSRET: u8 = 1 << 5;
const SELDATAENPOL: u8 = 1 << 1;
const SELDIPIF: u8 = 1 << 0;
const TEST_CLEAR: u8 = 1 << 5;
const PHY_LOCKED: u8 = 0x01;
const PHY_GEN2_ADDRESS: u8 = 0x69;
const PHY_I2C_WRITE: u8 = 0x10;
const I2C_DONE: u8 = 0x02;
const SCDC_CLEAR_POLLS: u32 = 100_000;
const I2C_ERROR: u8 = 0x01;
const I2CM_READ: u8 = 0x01;
const I2CM_READ_SEGMENT: u8 = 0x02;
const I2CM_WRITE: u8 = 0x10;
const I2CM_DONE_POLARITY: u8 = 0x08;
const I2CM_FAULT_POLARITIES: u8 = 0x80 | 0x08;
const DDC_ADDRESS: u8 = 0x50;
const DDC_SEGMENT_ADDRESS: u8 = 0x30;
const EDID_BLOCK_BYTES: usize = 128;

const PHY_CPCE_CTRL: u8 = 0x06;
const PHY_GMPCTRL: u8 = 0x15;
const PHY_CURRCTRL: u8 = 0x10;
const PHY_PLLPHBYCTRL: u8 = 0x13;
const PHY_MSM_CTRL: u8 = 0x17;
const PHY_MSM_FEEDBACK_CLOCK: u16 = 3 << 1;
const PHY_TXTERM: u8 = 0x19;
const PHY_CKSYMTXCTRL: u8 = 0x09;
const PHY_VLEVCTRL: u8 = 0x0e;
const PHY_CKCALCTRL: u8 = 0x05;
const PHY_CKCALCTRL_OVERRIDE: u16 = 1 << 15;

/// Why the transmitter could not do what was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdmiError {
    /// The sink did not answer on the DDC.
    NoSink,
    /// The PHY's tables do not reach the pixel clock.
    ClockTooFast,
    /// The PHY did not take a setting or lock in time.
    PhyTimedOut,
}

/// One row of the gen2 PHY's tables: the highest pixel clock in kHz it serves, and the
/// MPLL's charge pump and gain (`CPCE_CTRL`, `GMPCTRL`), the current (`CURRCTRL`), the clock
/// symbol control, termination and voltage level for 8-bit colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gen2Row {
    pub up_to_khz: u32,
    pub cpce: u16,
    pub gmp: u16,
    pub current: u16,
    pub symbol: u16,
    pub termination: u16,
    pub level: u16,
}

/// Rockchip's gen2 PHY settings for 8-bit RGB, by pixel clock, up to HDMI 1.4's 340 MHz.
pub const ROCKCHIP_GEN2_PHY: [Gen2Row; 14] = [
    row(27_000, 0x00b3, 0x0000, 0x0018, 0x8009, 0x0004, 0x0272),
    row(36_000, 0x00b3, 0x0000, 0x0018, 0x8009, 0x0004, 0x0272),
    row(40_000, 0x00b3, 0x0000, 0x0018, 0x8009, 0x0004, 0x0272),
    row(54_000, 0x0072, 0x0001, 0x0028, 0x8009, 0x0004, 0x0272),
    row(65_000, 0x0072, 0x0001, 0x0028, 0x8009, 0x0004, 0x0272),
    row(66_000, 0x013e, 0x0003, 0x0038, 0x8009, 0x0004, 0x0272),
    row(74_250, 0x0072, 0x0001, 0x0028, 0x8009, 0x0004, 0x0272),
    row(83_500, 0x0072, 0x0001, 0x0028, 0x802b, 0x0004, 0x028d),
    row(108_000, 0x0051, 0x0002, 0x0038, 0x802b, 0x0004, 0x028d),
    row(146_250, 0x0051, 0x0002, 0x0038, 0x802b, 0x0004, 0x028d),
    row(148_500, 0x0051, 0x0003, 0x0000, 0x802b, 0x0004, 0x028d),
    row(297_000, 0x0040, 0x0003, 0x0000, 0x8039, 0x0005, 0x028d),
    row(340_000, 0x0040, 0x0003, 0x0000, 0x8039, 0x0005, 0x028d),
    row(594_000, 0x1a40, 0x0003, 0x0000, 0x8039, 0x0000, 0x019d),
];

const fn row(
    up_to_khz: u32,
    cpce: u16,
    gmp: u16,
    current: u16,
    symbol: u16,
    termination: u16,
    level: u16,
) -> Gen2Row {
    Gen2Row {
        up_to_khz,
        cpce,
        gmp,
        current,
        symbol,
        termination,
        level,
    }
}

/// The row of `table` that serves `pixel_khz`.
pub fn gen2_row(table: &[Gen2Row], pixel_khz: u32) -> Option<Gen2Row> {
    table.iter().copied().find(|row| pixel_khz <= row.up_to_khz)
}

/// What drives the TMDS lanes.
pub enum Phy<'a> {
    /// The controller's own gen2 PHY, with these settings.
    Gen2(&'static [Gen2Row]),
    /// A PHY of the SoC's own, which this closure sets for a pixel clock in kHz: whether it
    /// came up.
    External(&'a mut dyn FnMut(u32) -> bool),
}

/// The transmitter, through its registers in `regs`, `stride` bytes apart (1 or 4).
#[derive(Debug)]
pub struct DwHdmi<R: RegisterIo> {
    regs: R,
    stride: usize,
}

impl<R: RegisterIo> DwHdmi<R> {
    pub const fn new(regs: R, stride: usize) -> Self {
        Self { regs, stride }
    }

    fn read(&self, register: usize) -> u8 {
        match self.stride {
            1 => self.regs.read8(register),
            stride => self.regs.read32(register * stride) as u8,
        }
    }

    fn write(&self, register: usize, value: u8) {
        match self.stride {
            1 => self.regs.write8(register, value),
            stride => self.regs.write32(register * stride, u32::from(value)),
        }
    }

    fn modify(&self, register: usize, clear: u8, set: u8) {
        self.write(register, self.read(register) & !clear | set);
    }

    fn wait(&self, register: usize, keep_waiting: &mut dyn FnMut() -> bool) -> Option<u8> {
        loop {
            let status = self.read(register) & (I2C_DONE | I2C_ERROR);
            if status != 0 {
                self.write(register, status);
                return Some(status);
            }
            if !keep_waiting() {
                return None;
            }
            core::hint::spin_loop();
        }
    }

    /// Whether a screen holds the hot-plug line up.
    pub fn hot_plugged(&self) -> bool {
        self.read(PHY_STAT0) & HOT_PLUGGED != 0
    }

    /// Reads EDID block `block` (0 the base block, 1 its first extension, 2 on through the
    /// segment pointer) into `out` over the DDC.
    pub fn read_edid(
        &self,
        block: u8,
        out: &mut [u8; EDID_BLOCK_BYTES],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), HdmiError> {
        self.ready_ddc(DDC_ADDRESS);
        let segment = block / 2;
        let base = (usize::from(block % 2)) * EDID_BLOCK_BYTES;
        if segment > 0 {
            self.write(I2CM_SEGADDR, DDC_SEGMENT_ADDRESS);
            self.write(I2CM_SEGPTR, segment);
        }
        for (index, byte) in out.iter_mut().enumerate() {
            self.write(I2CM_ADDRESS, (base + index) as u8);
            let operation = match segment > 0 {
                true => I2CM_READ_SEGMENT,
                false => I2CM_READ,
            };
            self.write(I2CM_OPERATION, operation);
            match self.wait(IH_I2CM_STAT0, keep_waiting) {
                Some(I2C_DONE) => *byte = self.read(I2CM_DATAI),
                _ => return Err(HdmiError::NoSink),
            }
        }
        Ok(())
    }

    fn ready_ddc(&self, target: u8) {
        self.write(I2CM_SOFTRSTZ, 0);
        self.write(I2CM_DIV, 0);
        self.write(I2CM_INT, I2CM_DONE_POLARITY);
        self.write(I2CM_CTLINT, I2CM_FAULT_POLARITIES);
        self.write(IH_I2CM_STAT0, I2C_DONE | I2C_ERROR);
        self.write(IH_MUTE_I2CM_STAT0, 0);
        self.write(I2CM_SLAVE, target);
    }

    /// Writes `value` to the sink's SCDC register `register` over the DDC.
    pub fn write_scdc(
        &self,
        register: u8,
        value: u8,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), HdmiError> {
        self.ready_ddc(super::hdmi_sink::SCDC_ADDRESS);
        self.write(I2CM_ADDRESS, register);
        self.write(I2CM_DATAO, value);
        self.write(I2CM_OPERATION, I2CM_WRITE);
        match self.wait(IH_I2CM_STAT0, keep_waiting) {
            Some(I2C_DONE) => Ok(()),
            _ => Err(HdmiError::NoSink),
        }
    }

    fn phy_write(
        &self,
        register: u8,
        value: u16,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), HdmiError> {
        self.write(IH_I2CMPHY_STAT0, 0xff);
        self.write(PHY_I2CM_ADDRESS, register);
        self.write(PHY_I2CM_DATAO_1, (value >> 8) as u8);
        self.write(PHY_I2CM_DATAO_0, value as u8);
        self.write(PHY_I2CM_OPERATION, PHY_I2C_WRITE);
        match self.wait(IH_I2CMPHY_STAT0, keep_waiting) {
            Some(I2C_DONE) => Ok(()),
            _ => Err(HdmiError::PhyTimedOut),
        }
    }

    fn power_up_gen2(
        &self,
        table: &[Gen2Row],
        pixel_khz: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), HdmiError> {
        let row = gen2_row(table, pixel_khz).ok_or(HdmiError::ClockTooFast)?;
        self.modify(PHY_CONF0, TXPWRON, PDDQ);
        self.modify(PHY_CONF0, 0, SVSRET | SELDATAENPOL);
        self.modify(PHY_CONF0, SELDIPIF, 0);
        self.write(MC_PHYRSTZ, 1);
        self.write(MC_PHYRSTZ, 0);
        self.write(MC_HEACPHY_RST, 1);
        self.modify(PHY_TST0, 0, TEST_CLEAR);
        self.write(PHY_I2CM_SLAVE, PHY_GEN2_ADDRESS);
        self.modify(PHY_TST0, TEST_CLEAR, 0);
        for (register, value) in [
            (PHY_CPCE_CTRL, row.cpce),
            (PHY_GMPCTRL, row.gmp),
            (PHY_CURRCTRL, row.current),
            (PHY_PLLPHBYCTRL, 0),
            (PHY_MSM_CTRL, PHY_MSM_FEEDBACK_CLOCK),
            (PHY_TXTERM, row.termination),
            (PHY_CKSYMTXCTRL, row.symbol),
            (PHY_VLEVCTRL, row.level),
            (PHY_CKCALCTRL, PHY_CKCALCTRL_OVERRIDE),
        ] {
            self.phy_write(register, value, keep_waiting)?;
        }
        self.modify(PHY_CONF0, 0, TXPWRON);
        self.modify(PHY_CONF0, PDDQ, 0);
        loop {
            if self.read(PHY_STAT0) & PHY_LOCKED != 0 {
                return Ok(());
            }
            if !keep_waiting() {
                return Err(HdmiError::PhyTimedOut);
            }
            core::hint::spin_loop();
        }
    }

    /// Sends `timing` as 8-bit RGB through `phy`: in HDMI mode when `hdmi_mode` (the sink's
    /// EDID names an HDMI sink), DVI mode otherwise. Above 340 MHz the sink's descrambler is
    /// switched on over SCDC and the transmitter scrambles, in HDMI mode.
    pub fn set_mode(
        &self,
        timing: &crate::edid::Timing,
        hdmi_mode: bool,
        phy: Phy<'_>,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), HdmiError> {
        let mut configuration = DATA_ENABLE_HIGH;
        if timing.horizontal_sync_positive {
            configuration |= HSYNC_HIGH;
        }
        if timing.vertical_sync_positive {
            configuration |= VSYNC_HIGH;
        }
        let scrambling = super::hdmi_sink::needs_scrambling(timing.clock_khz);
        if hdmi_mode || scrambling {
            configuration |= HDMI_MODE;
        }
        if scrambling {
            configuration |= HDCP_KEEPOUT;
        }
        self.write(FC_INVIDCONF, configuration);
        if scrambling {
            let mut write = |register: u8, value: u8| {
                self.write_scdc(register, value, &mut *keep_waiting).is_ok()
            };
            if !super::hdmi_sink::start_sink_scrambling(&mut write) {
                return Err(HdmiError::NoSink);
            }
            self.write(MC_SOFTWARE_RESETS, !TMDS_RESET_REQUEST);
            self.write(FC_SCRAMBLER, 1);
        } else {
            let (register, value) = super::hdmi_sink::scdc_tmds_config(false);
            let mut polls = SCDC_CLEAR_POLLS;
            let _ = self.write_scdc(register, value, &mut || {
                polls -= 1;
                polls > 0 && keep_waiting()
            });
            self.write(FC_SCRAMBLER, 0);
        }
        let pairs = [
            (FC_INHACTV0, timing.width),
            (FC_INHBLANK0, timing.horizontal_blank),
            (FC_INVACTV0, timing.height),
            (FC_HSYNCINDELAY0, timing.horizontal_sync_offset),
            (FC_HSYNCINWIDTH0, timing.horizontal_sync_width),
        ];
        for (register, value) in pairs {
            self.write(register, value as u8);
            self.write(register + 1, (value >> 8) as u8);
        }
        self.write(FC_INVBLANK, timing.vertical_blank as u8);
        self.write(FC_VSYNCINDELAY, timing.vertical_sync_offset as u8);
        self.write(FC_VSYNCINWIDTH, timing.vertical_sync_width as u8);
        self.write(FC_CTRLDUR, 12);
        self.write(FC_EXCTRLDUR, 32);
        self.write(FC_EXCTRLSPAC, 1);
        for (register, value) in FC_PREAMBLES {
            self.write(register, value);
        }
        self.write(TX_INVID0, RGB_8_BITS);
        self.write(TX_INSTUFFING, STUFF_ALL_CHANNELS);
        for register in TX_STUFFED_DATA {
            self.write(register, 0);
        }
        self.write(VP_PR_CD, COLOR_DEPTH_24);
        self.modify(FC_DATAUTO3, GCP_AUTO, 0);
        self.write(VP_STUFF, VP_STUFF_BYPASS);
        self.write(VP_REMAP, 0);
        self.write(VP_CONF, VP_CONF_BYPASS);
        self.write(MC_CLKDIS, CLOCKS_OFF_BUT_PIXEL_AND_TMDS);
        self.write(MC_FLOWCTRL, CSC_BYPASS);
        match phy {
            Phy::Gen2(table) => self.power_up_gen2(table, timing.clock_khz, keep_waiting),
            Phy::External(power_up) => match power_up(timing.clock_khz) {
                true => Ok(()),
                false => Err(HdmiError::PhyTimedOut),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn the_phy_table_serves_each_clock_from_the_first_row_that_reaches_it() {
        assert_eq!(gen2_row(&ROCKCHIP_GEN2_PHY, 25_175).unwrap().cpce, 0x00b3);
        let full_hd = gen2_row(&ROCKCHIP_GEN2_PHY, 148_500).unwrap();
        assert_eq!((full_hd.gmp, full_hd.symbol), (0x0003, 0x802b));
        assert_eq!(gen2_row(&ROCKCHIP_GEN2_PHY, 594_000).unwrap().level, 0x019d);
        assert_eq!(gen2_row(&ROCKCHIP_GEN2_PHY, 600_000), None);
    }

    #[test]
    fn the_frame_composer_takes_each_timing_low_byte_first_on_word_registers() {
        let regs = FakeRegs::default();
        regs.script_reads(0x3004 * 4, &[1]);
        regs.script_reads(0x0108 * 4, &[I2C_DONE as u32; 9]);
        let hdmi = DwHdmi::new(regs, 4);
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
        let set = hdmi.set_mode(&timing, false, Phy::Gen2(&ROCKCHIP_GEN2_PHY), &mut || true);
        assert_eq!(set, Ok(()));
        let writes = hdmi.regs.writes();
        assert!(writes.contains(&(FC_INVIDCONF * 4, 0x70)));
        assert!(writes.contains(&(FC_INHACTV0 * 4, 0x80)));
        assert!(writes.contains(&((FC_INHACTV0 + 1) * 4, 0x07)));
        assert!(writes.contains(&(PHY_I2CM_ADDRESS * 4, u32::from(PHY_CKCALCTRL))));
    }
}
