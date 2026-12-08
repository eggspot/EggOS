//! The display clock controller's clocks for the eDP controller (DisplayPort controller 3) on
//! the SC8280XP and the Snapdragon X's X1E80100 (#199): its AUX clock from the 19.2 MHz crystal,
//! its link clock straight from the PHY's link clock, and its pixel clock divided from the
//! PHY's VCO divider output by an M/N counter. A root clock generator takes its source and
//! divider (and M, N and D) then applies them on `UPDATE`, which clears once done; a branch
//! clock is switched on in its control register and reports itself running by clearing
//! `CLOCK_OFF`.

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the controllers this driver knows.
pub const COMPATIBLE: [&[u8]; 2] = [b"qcom,sc8280xp-dispcc0", b"qcom,x1e80100-dispcc"];

const ROOT_UPDATE: u32 = 1 << 0;
const ROOT_ENABLED: u32 = 1 << 1;
const ROOT_CONFIGURATION: usize = 0x4;
const ROOT_M: usize = 0x8;
const ROOT_N: usize = 0xc;
const ROOT_D: usize = 0x10;
const SOURCE_SHIFT: u32 = 8;
const DUAL_EDGE: u32 = 2 << 12;
const FROM_PHY_LINK_CLOCK: u32 = 4;
const FROM_PHY_VCO_DIVIDER: u32 = 3;
const MND_MASK: u32 = 0xffff;
const BRANCH_ENABLED: u32 = 1 << 0;
const CLOCK_OFF: u32 = 1 << 31;

/// Where one chip keeps the eDP controller's clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdpClocks {
    aux_root: usize,
    link_root: usize,
    pixel_root: usize,
    aux: usize,
    link: usize,
    link_interface: usize,
    pixel: usize,
}

const SC8280XP: EdpClocks = EdpClocks {
    aux_root: 0x234c,
    link_root: 0x2318,
    pixel_root: 0x2300,
    aux: 0x20b8,
    link: 0x20ac,
    link_interface: 0x20b0,
    pixel: 0x20a8,
};

const X1E80100: EdpClocks = EdpClocks {
    aux_root: 0x82d4,
    link_root: 0x82b8,
    pixel_root: 0x82a0,
    aux: 0x80a0,
    link: 0x8098,
    link_interface: 0x809c,
    pixel: 0x8094,
};

impl EdpClocks {
    /// The clocks of a display clock controller's `compatible` string.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"qcom,sc8280xp-dispcc0" => Some(SC8280XP),
            b"qcom,x1e80100-dispcc" => Some(X1E80100),
            _ => None,
        }
    }
}

/// The controller, through its registers in `regs`, with the chip's clock places.
#[derive(Debug)]
pub struct DisplayClocks<R: RegisterIo> {
    pub regs: R,
    pub places: EdpClocks,
}

impl<R: RegisterIo> DisplayClocks<R> {
    fn wait(&self, done: &dyn Fn(&R) -> bool, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        loop {
            if done(&self.regs) {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    fn apply(&self, root: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let command = self.regs.read32(root);
        self.regs
            .write32(root, command | ROOT_UPDATE | ROOT_ENABLED);
        self.wait(&|regs| regs.read32(root) & ROOT_UPDATE == 0, keep_waiting)
    }

    fn branch(&self, register: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let value = self.regs.read32(register);
        self.regs.write32(register, value | BRANCH_ENABLED);
        self.wait(&|regs| regs.read32(register) & CLOCK_OFF == 0, keep_waiting)
    }

    /// Runs the AUX clock from the crystal, so AUX transactions reach the sink.
    pub fn start_aux(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let root = self.places.aux_root;
        self.regs.write32(root + ROOT_CONFIGURATION, 0);
        self.apply(root, keep_waiting) && self.branch(self.places.aux, keep_waiting)
    }

    /// Takes the link clock from the PHY and the pixel clock from the PHY's VCO divider
    /// output (`vco_khz`) at `pixel_khz` through the M/N counter; the PHY's PLL must run.
    pub fn start_stream(
        &self,
        vco_khz: u64,
        pixel_khz: u64,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let link = self.places.link_root;
        self.regs
            .write32(link + ROOT_CONFIGURATION, FROM_PHY_LINK_CLOCK << SOURCE_SHIFT);
        if !self.apply(link, keep_waiting) {
            return false;
        }
        let (m, n) = super::qualcomm_dp::best_fraction(pixel_khz, vco_khz, u64::from(MND_MASK));
        let (m, n) = (m as u32, n as u32);
        let pixel = self.places.pixel_root;
        let d = n.clamp(m, 2 * (n - m).max(1));
        self.regs.write32(pixel + ROOT_M, m & MND_MASK);
        self.regs.write32(pixel + ROOT_N, !(n - m) & MND_MASK);
        self.regs.write32(pixel + ROOT_D, !d & MND_MASK);
        let mut configuration = FROM_PHY_VCO_DIVIDER << SOURCE_SHIFT;
        if m != n {
            configuration |= DUAL_EDGE;
        }
        self.regs
            .write32(pixel + ROOT_CONFIGURATION, configuration);
        self.apply(pixel, keep_waiting)
            && [self.places.link, self.places.link_interface, self.places.pixel]
                .into_iter()
                .all(|branch| self.branch(branch, keep_waiting))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn the_pixel_clock_divides_the_vco_output_through_m_and_n() {
        let clocks = DisplayClocks {
            regs: FakeRegs::default(),
            places: EdpClocks::of_compatible(b"qcom,x1e80100-dispcc").unwrap(),
        };
        assert!(clocks.start_stream(1_350_000, 337_500, &mut || false));
        let writes = clocks.regs.writes();
        assert!(writes.contains(&(0x82b8 + ROOT_CONFIGURATION, 4 << 8)));
        assert!(writes.contains(&(0x82a0 + ROOT_M, 1)));
        assert!(writes.contains(&(0x82a0 + ROOT_N, !3u32 & 0xffff)));
        assert!(writes.contains(&(0x82a0 + ROOT_CONFIGURATION, 3 << 8 | DUAL_EDGE)));
        assert!(writes.contains(&(0x8094, BRANCH_ENABLED)));
    }
}
