//! The MSM8996's multimedia clock controller, as far as the display needs it (#198, #229): the
//! MDSS power domains, the MDP's core clock (300 MHz from GPLL0 when the bootloader left it
//! off), the HDMI transmitter's 19.2 MHz core and bus clocks, the pixel clock taken straight
//! from the HDMI PHY's PLL, and DSI 0's byte, pixel and escape clocks. A root clock generator
//! takes a new source and divider in its configuration register and applies them on `UPDATE`,
//! which clears once done; a branch clock is switched on in its control register and reports
//! itself running by clearing `CLOCK_OFF`.
//!
//! The MSM8974's and APQ8084's controllers keep their display clocks at the same places (#234): it has no
//! MMAGIC domain, its MDSS bus runs through the MMSS NoC clocks, and its MDP core clock runs at
//! 240 MHz from GPLL0. Either DSI host's byte and pixel clocks may come from either PHY's PLL,
//! as a panel bonded to both hosts needs, and the vsync clock paces command-mode panels.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the controller.
pub const COMPATIBLE: &[u8] = b"qcom,mmcc-msm8996";

/// The device tree `compatible` strings of the MSM8974's and the APQ8084's controllers, which
/// keep their display clocks at the same places.
pub const MSM8974_FAMILY: [&[u8]; 2] = [b"qcom,mmcc-msm8974", b"qcom,mmcc-apq8084"];

const MMAGIC_MDSS_DOMAIN: usize = 0x247c;
const MDSS_DOMAIN: usize = 0x2304;
const SOFTWARE_COLLAPSE: u32 = 1 << 0;
const POWERED_ON: u32 = 1 << 31;

const MDP_ROOT: usize = 0x2040;
const PIXEL_ROOT: usize = 0x2060;
const HDMI_ROOT: usize = 0x2100;
const DSI_0_PIXEL_ROOT: usize = 0x2000;
const DSI_0_BYTE_ROOT: usize = 0x2120;
const DSI_0_ESCAPE_ROOT: usize = 0x2160;
const DSI_ROOT_STRIDE: usize = 0x20;
const DSI_BRANCH_STRIDE: usize = 4;
const VSYNC_ROOT: usize = 0x2080;
const ROOT_UPDATE: u32 = 1 << 0;
const ROOT_ENABLED: u32 = 1 << 1;
const ROOT_CONFIGURATION: usize = 4;
const SOURCE_SHIFT: u32 = 8;
const MDP_FROM_GPLL0_BY_2: u32 = 5 << SOURCE_SHIFT | 3;
const MDP_FROM_GPLL0_BY_2_5: u32 = 5 << SOURCE_SHIFT | 4;
const FROM_CRYSTAL: u32 = 0;
const FROM_HDMI_PLL: u32 = 1 << SOURCE_SHIFT;

const MMAGIC_MDSS_AXI: usize = 0x2474;
const MDSS_AHB: usize = 0x2308;
const HDMI_AHB: usize = 0x230c;
const MDSS_AXI: usize = 0x2310;
const MDP_CORE: usize = 0x231c;
const PIXEL: usize = 0x2324;
const HDMI_CORE: usize = 0x2338;
const DSI_0_PIXEL: usize = 0x2314;
const DSI_0_BYTE: usize = 0x233c;
const DSI_0_ESCAPE: usize = 0x2344;
const VSYNC: usize = 0x2328;
const MMSS_NOC_AXI: usize = 0x506c;
const MMSS_S0_AXI: usize = 0x5064;
const BRANCH_ENABLED: u32 = 1 << 0;
const CLOCK_OFF: u32 = 1 << 31;

/// The controller, through its registers in `regs`.
#[derive(Debug)]
pub struct Mmcc<R: RegisterIo> {
    pub regs: R,
}

impl<R: RegisterIo> Mmcc<R> {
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

    fn power_domain(&self, register: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let value = self.regs.read32(register);
        if value & POWERED_ON != 0 {
            return true;
        }
        self.regs.write32(register, value & !SOFTWARE_COLLAPSE);
        self.wait(
            &|regs| regs.read32(register) & POWERED_ON != 0,
            keep_waiting,
        )
    }

    fn root(
        &self,
        root: usize,
        configuration: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        self.regs.write32(root + ROOT_CONFIGURATION, configuration);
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

    /// Powers the MDSS up and runs its bus and MDP clocks, the MDP's at 300 MHz when the
    /// bootloader left it off: whether everything came up before `keep_waiting` gave up.
    pub fn power_up_display(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        if !self.power_domain(MMAGIC_MDSS_DOMAIN, keep_waiting)
            || !self.power_domain(MDSS_DOMAIN, keep_waiting)
        {
            return false;
        }
        let mdp_running = self.regs.read32(MDP_CORE) & CLOCK_OFF == 0;
        if !mdp_running && !self.root(MDP_ROOT, MDP_FROM_GPLL0_BY_2, keep_waiting) {
            return false;
        }
        [MMAGIC_MDSS_AXI, MDSS_AHB, MDSS_AXI, MDP_CORE]
            .into_iter()
            .all(|branch| self.branch(branch, keep_waiting))
    }

    /// Runs the HDMI transmitter's core clock from the crystal and its bus clock, so its DDC
    /// works.
    pub fn ungate_hdmi(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        self.root(HDMI_ROOT, FROM_CRYSTAL, keep_waiting)
            && self.branch(HDMI_AHB, keep_waiting)
            && self.branch(HDMI_CORE, keep_waiting)
    }

    /// Powers the MSM8974's MDSS up and runs its bus clocks and its MDP's at 240 MHz when the
    /// bootloader left it off.
    pub fn power_up_msm8974_display(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        if !self.power_domain(MDSS_DOMAIN, keep_waiting) {
            return false;
        }
        let mdp_running = self.regs.read32(MDP_CORE) & CLOCK_OFF == 0;
        if !mdp_running && !self.root(MDP_ROOT, MDP_FROM_GPLL0_BY_2_5, keep_waiting) {
            return false;
        }
        [MMSS_S0_AXI, MMSS_NOC_AXI, MDSS_AHB, MDSS_AXI, MDP_CORE]
            .into_iter()
            .all(|branch| self.branch(branch, keep_waiting))
    }

    /// Takes DSI 0's byte and pixel clocks straight from its PHY's PLL, which must be running,
    /// and its escape clock from the crystal (#229).
    pub fn start_dsi_0(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        self.start_dsi(0, 0, keep_waiting)
    }

    /// Takes DSI host `host`'s (0 or 1) byte and pixel clocks straight from the PLL of PHY
    /// `pll` (0 or 1), which must be running, and its escape clock from the crystal.
    pub fn start_dsi(
        &self,
        host: usize,
        pll: usize,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let roots = host.min(1) * DSI_ROOT_STRIDE;
        let branches = host.min(1) * DSI_BRANCH_STRIDE;
        let from_pll = (pll.min(1) as u32 + 1) << SOURCE_SHIFT;
        self.root(DSI_0_ESCAPE_ROOT + roots, FROM_CRYSTAL, keep_waiting)
            && self.root(DSI_0_BYTE_ROOT + roots, from_pll, keep_waiting)
            && self.root(DSI_0_PIXEL_ROOT + roots, from_pll, keep_waiting)
            && [DSI_0_ESCAPE, DSI_0_BYTE, DSI_0_PIXEL]
                .into_iter()
                .all(|branch| self.branch(branch + branches, keep_waiting))
    }

    /// Runs the 19.2 MHz vsync clock that paces a command-mode panel's tear check.
    pub fn start_vsync(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        self.root(VSYNC_ROOT, FROM_CRYSTAL, keep_waiting) && self.branch(VSYNC, keep_waiting)
    }

    /// Takes the pixel clock straight from the HDMI PHY's PLL, which must be running.
    pub fn pixel_clock_from_hdmi_pll(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        self.root(PIXEL_ROOT, FROM_HDMI_PLL, keep_waiting) && self.branch(PIXEL, keep_waiting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_collapsed_domain_is_powered_and_a_dark_mdp_clock_is_set_from_gpll0() {
        let regs = FakeRegs::default();
        regs.script_reads(MDSS_DOMAIN, &[SOFTWARE_COLLAPSE, POWERED_ON]);
        regs.script_reads(MMAGIC_MDSS_DOMAIN, &[POWERED_ON]);
        regs.script_reads(MDP_CORE, &[CLOCK_OFF]);
        let mmcc = Mmcc { regs };
        assert!(mmcc.power_up_display(&mut || false));
        let writes = mmcc.regs.writes();
        assert!(writes.contains(&(MDSS_DOMAIN, 0)));
        assert!(writes.contains(&(MDP_ROOT + 4, 5 << 8 | 3)));
        assert!(writes.contains(&(MDP_ROOT, ROOT_UPDATE | ROOT_ENABLED)));
        assert!(writes.contains(&(MDP_CORE, BRANCH_ENABLED)));
    }

    #[test]
    fn the_second_dsi_host_can_take_its_clocks_from_the_first_pll() {
        let mmcc = Mmcc {
            regs: FakeRegs::default(),
        };
        assert!(mmcc.start_dsi(1, 0, &mut || false));
        let writes = mmcc.regs.writes();
        assert!(writes.contains(&(DSI_0_BYTE_ROOT + 0x20 + 4, 1 << 8)));
        assert!(writes.contains(&(DSI_0_PIXEL_ROOT + 0x20 + 4, 1 << 8)));
        assert!(writes.contains(&(0x2340, BRANCH_ENABLED)));
        assert!(mmcc.start_vsync(&mut || false));
        assert!(mmcc.regs.writes().contains(&(VSYNC, BRANCH_ENABLED)));
    }

    #[test]
    fn the_pixel_clock_follows_the_hdmi_pll() {
        let mmcc = Mmcc {
            regs: FakeRegs::default(),
        };
        assert!(mmcc.pixel_clock_from_hdmi_pll(&mut || false));
        let writes = mmcc.regs.writes();
        assert!(writes.contains(&(PIXEL_ROOT + 4, 1 << 8)));
        assert!(writes.contains(&(PIXEL, BRANCH_ENABLED)));
    }
}
