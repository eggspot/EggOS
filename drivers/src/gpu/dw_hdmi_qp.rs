//! The DesignWare HDMI QP transmitter of the RK3588 (#223): its DDC master reads the screen's
//! EDID one byte at a time (the byte's address in the interface control register, a read
//! started, `OP_DONE` or `NACK_RCVD` raised in the second main unit's interrupt status), and its
//! link is switched to DVI with HDCP 2 bypassed. Unlike the older transmitter it takes no timing
//! of its own: the VOP2 drives it directly and the PHY's PLL sets the TMDS rate.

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

/// Why a DDC read failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DdcError {
    TimedOut,
    NoSink,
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
        self.regs
            .write32(MAIN_1_CLEAR, DONE | NOT_ACKNOWLEDGED);
    }

    /// Reads EDID block `block` (0 or 1) into `out` over the DDC.
    pub fn read_edid(
        &self,
        block: u8,
        out: &mut [u8; crate::edid::BLOCK_BYTES],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), DdcError> {
        let interrupts = DONE | NOT_ACKNOWLEDGED;
        self.modify(MAIN_1_MASK, interrupts, interrupts);
        self.modify(DDC_INTERFACE, TARGET_MASK, EDID_ADDRESS << TARGET_SHIFT);
        let first = u32::from(block) * crate::edid::BLOCK_BYTES as u32;
        let mut result = Ok(());
        for (index, byte) in out.iter_mut().enumerate() {
            let address = (first + index as u32) & 0xff;
            self.modify(
                DDC_INTERFACE,
                BYTE_ADDRESS_MASK,
                address << BYTE_ADDRESS_SHIFT,
            );
            self.modify(DDC_INTERFACE, OPERATION_MASK, READ);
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
            match status {
                None => result = Err(DdcError::TimedOut),
                Some(status) if status & NOT_ACKNOWLEDGED != 0 => result = Err(DdcError::NoSink),
                Some(_) => *byte = self.regs.read32(DDC_READ_DATA) as u8,
            }
            self.modify(DDC_INTERFACE, OPERATION_MASK, 0);
            if result.is_err() {
                self.regs.write32(DDC_CONTROL, DDC_RESET);
                break;
            }
        }
        self.modify(MAIN_1_MASK, interrupts, 0);
        result
    }

    /// Switches the link to DVI: no infoframes, no audio, HDCP 2 bypassed.
    pub fn enable_dvi(&self) {
        self.modify(HDCP2_LOGIC, HDCP2_BYPASS, HDCP2_BYPASS);
        self.modify(LINK, DVI, DVI);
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
