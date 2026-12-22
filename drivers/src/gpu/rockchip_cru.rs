//! The RK3399's clock and reset unit, as far as its displays need it (#197): the video PLL
//! (VPLL), set to a screen's pixel clock from the 24 MHz crystal, and each VOP's display clock
//! taken from it undivided; the HDMI controller's clocks ungated. The RK3568's the same way
//! through its HDMI PLL (HPLL), in the PMU's CRU, or for a panel its video PLL, so a panel and an
//! HDMI screen are lit at the same time (#236). The RK3588 clocks a VOP2 port from its first
//! video PLL (V0PLL) when an HDMI 2.1 link's PHY runs at the link rate, not the pixel rate
//! (#233); Linux's `clk-rk3588.c` names its places. Every CRU register takes a
//! write mask in its upper half. Places and fields are from the RK3399 TRM's CRU chapter, read
//! alongside Linux's `drivers/clk/rockchip/clk-rk3399.c` and `clk-pll.c`.

use crate::io::RegisterIo;

/// The device tree `compatible` string of the RK3399's CRU.
pub const COMPATIBLE: &[u8] = b"rockchip,rk3399-cru";

const REFERENCE_HZ: u64 = 24_000_000;
const VCO_LOWEST_HZ: u64 = 800_000_000;
const VCO_HIGHEST_HZ: u64 = 3_200_000_000;
const FRACTION_BITS: u32 = 24;
const VPLL: usize = 0x00c0;
const PLL_LOCKED: u32 = 1 << 31;
const DSMPD_SHIFT: u32 = 3;
const MODE_SHIFT: u32 = 8;
const MODE_SLOW: u32 = 0;
const MODE_NORMAL: u32 = 1;
const CLOCK_SELECT: usize = 0x0100;
const CLOCK_GATE: usize = 0x0300;
const VOP_DCLK_SELECT: [usize; 2] = [49, 50];
const VOP_DCLK_GATE: (usize, [u32; 2]) = (10, [12, 13]);
const HDMI_GATES: [(usize, u32); 2] = [(29, 6), (11, 6)];
const DCLK_DIVIDER_MASK: u32 = 0xff;
const DCLK_SOURCE_SHIFT: u32 = 8;
const DCLK_SOURCE_MASK: u32 = 0x3;
const DCLK_SOURCE_VPLL: u32 = 0;
const DCLK_FRACTIONAL_SHIFT: u32 = 11;

/// A PLL's dividers: the output is the 24 MHz reference over `refdiv`, times `fbdiv` plus
/// `frac` 2^24ths, over `postdiv1` and `postdiv2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PllSetting {
    pub refdiv: u32,
    pub fbdiv: u32,
    pub postdiv1: u32,
    pub postdiv2: u32,
    pub frac: u32,
}

impl PllSetting {
    /// The frequency it runs at, in Hz.
    pub fn hz(&self) -> u64 {
        let whole = REFERENCE_HZ * u64::from(self.fbdiv);
        let part = (REFERENCE_HZ * u64::from(self.frac)) >> FRACTION_BITS;
        (whole + part) / u64::from(self.refdiv * self.postdiv1 * self.postdiv2)
    }
}

/// The dividers that run a PLL at `hz`: the smallest post-divider product that puts the
/// oscillator between 800 MHz and 3.2 GHz, the fractional part taking up what an integer
/// feedback divider cannot.
pub fn pll_setting(hz: u64) -> Option<PllSetting> {
    if hz == 0 {
        return None;
    }
    let mut products: [(u32, u32); 28] = [(0, 0); 28];
    let mut count = 0;
    for postdiv1 in 1..=7u32 {
        for postdiv2 in 1..=postdiv1 {
            products[count] = (postdiv1, postdiv2);
            count += 1;
        }
    }
    products[..count].sort_by_key(|&(first, second)| first * second);
    products[..count].iter().find_map(|&(postdiv1, postdiv2)| {
        let vco = hz * u64::from(postdiv1 * postdiv2);
        if !(VCO_LOWEST_HZ..=VCO_HIGHEST_HZ).contains(&vco) {
            return None;
        }
        let fbdiv = (vco / REFERENCE_HZ) as u32;
        let frac = (((vco % REFERENCE_HZ) << FRACTION_BITS) / REFERENCE_HZ) as u32;
        Some(PllSetting {
            refdiv: 1,
            fbdiv,
            postdiv1,
            postdiv2,
            frac,
        })
    })
}

fn masked(value: u32, mask: u32, shift: u32) -> u32 {
    (mask << shift) << 16 | (value & mask) << shift
}

/// The RK3399's CRU, through its registers in `regs`.
#[derive(Debug)]
pub struct Cru<R: RegisterIo> {
    regs: R,
}

impl<R: RegisterIo> Cru<R> {
    pub const fn new(regs: R) -> Self {
        Self { regs }
    }

    /// Runs the video PLL at `setting`: the PLL's output slowed to the crystal while the
    /// dividers change, then back once it locks; whether it locked in time.
    pub fn set_video_pll(
        &self,
        setting: &PllSetting,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let control = |index: usize| VPLL + 4 * index;
        self.regs
            .write32(control(3), masked(MODE_SLOW, 0x3, MODE_SHIFT));
        self.regs
            .write32(control(0), masked(setting.fbdiv, 0xfff, 0));
        self.regs.write32(
            control(1),
            masked(setting.refdiv, 0x3f, 0)
                | masked(setting.postdiv1, 0x7, 8)
                | masked(setting.postdiv2, 0x7, 12),
        );
        let kept = self.regs.read32(control(2)) & !0xff_ffff;
        self.regs
            .write32(control(2), kept | setting.frac & 0xff_ffff);
        let integer = u32::from(setting.frac == 0);
        self.regs
            .write32(control(3), masked(integer, 0x1, DSMPD_SHIFT));
        let locked = loop {
            if self.regs.read32(control(2)) & PLL_LOCKED != 0 {
                break true;
            }
            if !keep_waiting() {
                break false;
            }
            core::hint::spin_loop();
        };
        self.regs
            .write32(control(3), masked(MODE_NORMAL, 0x3, MODE_SHIFT));
        locked
    }

    /// Clocks VOP `vop` (0 the big one, 1 the little one) straight from the video PLL.
    pub fn take_display_clock_from_video_pll(&self, vop: usize) {
        let vop = vop.min(1);
        let select = CLOCK_SELECT + 4 * VOP_DCLK_SELECT[vop];
        self.regs.write32(
            select,
            masked(0, DCLK_DIVIDER_MASK, 0)
                | masked(DCLK_SOURCE_VPLL, DCLK_SOURCE_MASK, DCLK_SOURCE_SHIFT)
                | masked(0, 0x1, DCLK_FRACTIONAL_SHIFT),
        );
        let (gate, bits) = VOP_DCLK_GATE;
        self.regs
            .write32(CLOCK_GATE + 4 * gate, masked(0, 0x1, bits[vop]));
    }

    /// Ungates each `(gate register, bit)` of `gates`.
    pub fn ungate(&self, gates: &[(usize, u32)]) {
        for &(gate, bit) in gates {
            self.regs
                .write32(CLOCK_GATE + 4 * gate, masked(0, 0x1, bit));
        }
    }

    /// Ungates the HDMI controller's register clock and its 24 MHz reference.
    pub fn ungate_hdmi(&self) {
        for (gate, bit) in HDMI_GATES {
            self.regs
                .write32(CLOCK_GATE + 4 * gate, masked(0, 0x1, bit));
        }
    }
}

/// The eDP transmitter's clocks: its core, register and bus clocks.
pub const EDP_GATES: [(usize, u32); 4] = [(11, 8), (11, 11), (32, 12), (32, 13)];

/// The first DSI host's clocks: its register clock and the D-PHY's reference and test clocks.
pub const DSI_GATES: [(usize, u32); 5] = [(29, 1), (11, 14), (21, 0), (11, 15), (21, 1)];

/// The device tree `compatible` strings of the RK3568's CRU and PMU CRU.
pub const RK3568_COMPATIBLE: &[u8] = b"rockchip,rk3568-cru";
pub const RK3568_PMU_COMPATIBLE: &[u8] = b"rockchip,rk3568-pmucru";

const RK3568_HPLL: usize = 0x0040;
const RK3568_VPLL: usize = 0x00a0;
const RK3568_CRU_MODE: usize = 0x00c0;
const RK3568_VPLL_MODE_SHIFT: u32 = 12;
const RK3568_DCLK_SOURCE_VPLL: u32 = 1;
const RK3568_PMU_MODE: usize = 0x0080;
const RK3568_HPLL_MODE_SHIFT: u32 = 2;
const RK3568_PLL_LOCKED: u32 = 1 << 10;
const RK3568_DSMPD_SHIFT: u32 = 12;
const RK3568_VOP_DCLK_SELECT: [usize; 3] = [39, 40, 41];
const RK3568_VOP_DCLK_GATE: (usize, [u32; 3]) = (20, [10, 11, 12]);
const RK3568_DCLK_SOURCE_SHIFT: u32 = 10;
const RK3568_DCLK_SOURCE_HPLL: u32 = 0;
const RK3568_HDMI_GATES: [(usize, u32); 2] = [(21, 3), (21, 4)];
const RK3568_DSI_0_GATES: [(usize, u32); 2] = [(21, 6), (33, 14)];
const RK3568_DSI_0_PHY_REFERENCE_GATE: (usize, u32) = (2, 3);
const RK3568_PMU_CLOCK_GATE: usize = 0x180;

/// The RK3568's clocks a display needs: the HDMI PLL (HPLL) in the PMU CRU, which clocks both
/// video port 0 and the HDMI transmitter's reference, the main CRU's display clocks and HDMI
/// gates, and DSI host 0's gates with its D-PHY's reference (#227).
#[derive(Debug)]
pub struct Rk3568Clocks<R: RegisterIo> {
    pub cru: R,
    pub pmu_cru: R,
}

fn run_rk3568_pll(
    regs: &impl RegisterIo,
    pll: usize,
    (mode_register, mode_shift): (usize, u32),
    setting: &PllSetting,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    let control = |index: usize| pll + 4 * index;
    let mode = |value: u32| masked(value, 0x3, mode_shift);
    regs.write32(mode_register, mode(MODE_SLOW));
    regs.write32(
        control(0),
        masked(setting.fbdiv, 0xfff, 0) | masked(setting.postdiv1, 0x7, 12),
    );
    let integer = u32::from(setting.frac == 0);
    regs.write32(
        control(1),
        masked(setting.refdiv, 0x3f, 0)
            | masked(setting.postdiv2, 0x7, 6)
            | masked(integer, 0x1, RK3568_DSMPD_SHIFT),
    );
    let kept = regs.read32(control(2)) & !0xff_ffff;
    regs.write32(control(2), kept | setting.frac & 0xff_ffff);
    let locked = loop {
        if regs.read32(control(1)) & RK3568_PLL_LOCKED != 0 {
            break true;
        }
        if !keep_waiting() {
            break false;
        }
        core::hint::spin_loop();
    };
    regs.write32(mode_register, mode(MODE_NORMAL));
    locked
}

impl<R: RegisterIo> Rk3568Clocks<R> {
    /// Runs the HDMI PLL at `setting`, slowed to the crystal while it changes; whether it
    /// locked in time.
    pub fn set_hdmi_pll(
        &self,
        setting: &PllSetting,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let mode = (RK3568_PMU_MODE, RK3568_HPLL_MODE_SHIFT);
        run_rk3568_pll(&self.pmu_cru, RK3568_HPLL, mode, setting, keep_waiting)
    }

    /// Runs the video PLL at `setting`, slowed to the crystal while it changes; whether it
    /// locked in time.
    pub fn set_video_pll(
        &self,
        setting: &PllSetting,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let mode = (RK3568_CRU_MODE, RK3568_VPLL_MODE_SHIFT);
        run_rk3568_pll(&self.cru, RK3568_VPLL, mode, setting, keep_waiting)
    }

    /// Clocks video port `port` (0 to 2) straight from the HDMI PLL.
    pub fn take_display_clock_from_hdmi_pll(&self, port: usize) {
        self.take_display_clock(port, RK3568_DCLK_SOURCE_HPLL);
    }

    /// Clocks video port `port` (0 to 2) straight from the video PLL.
    pub fn take_display_clock_from_video_pll(&self, port: usize) {
        self.take_display_clock(port, RK3568_DCLK_SOURCE_VPLL);
    }

    fn take_display_clock(&self, port: usize, source: u32) {
        let port = port.min(2);
        self.cru.write32(
            CLOCK_SELECT + 4 * RK3568_VOP_DCLK_SELECT[port],
            masked(0, DCLK_DIVIDER_MASK, 0)
                | masked(source, DCLK_SOURCE_MASK, RK3568_DCLK_SOURCE_SHIFT),
        );
        let (gate, bits) = RK3568_VOP_DCLK_GATE;
        self.cru
            .write32(CLOCK_GATE + 4 * gate, masked(0, 0x1, bits[port]));
    }

    /// Ungates DSI host 0's register clock, its D-PHY's register clock and the D-PHY's 24 MHz
    /// reference.
    pub fn ungate_dsi_0(&self) {
        for (gate, bit) in RK3568_DSI_0_GATES {
            self.cru.write32(CLOCK_GATE + 4 * gate, masked(0, 0x1, bit));
        }
        let (gate, bit) = RK3568_DSI_0_PHY_REFERENCE_GATE;
        self.pmu_cru
            .write32(RK3568_PMU_CLOCK_GATE + 4 * gate, masked(0, 0x1, bit));
    }

    /// Ungates the HDMI transmitter's register clock and its 24 MHz reference.
    pub fn ungate_hdmi(&self) {
        for (gate, bit) in RK3568_HDMI_GATES {
            self.cru.write32(CLOCK_GATE + 4 * gate, masked(0, 0x1, bit));
        }
    }
}

/// The device tree `compatible` string of the RK3588's CRU, whose register window holds the
/// PMU1 CRU too.
pub const RK3588_COMPATIBLE: &[u8] = b"rockchip,rk3588-cru";

const RK3588_CLOCK_SELECT: usize = 0x300;
const RK3588_CLOCK_GATE: usize = 0x800;
const RK3588_SOFT_RESET: usize = 0xa00;
const RK3588_PMU1: usize = 0x3_0000;
const RK3588_HDMI_GATES: [[(usize, u32); 4]; 2] = [
    [(60, 11), (61, 0), (72, 5), (52, 13)],
    [(61, 2), (61, 7), (72, 6), (52, 13)],
];
const RK3588_PHY_RESETS: [[(usize, u32); 2]; 2] = [[(72, 14), (72, 12)], [(73, 1), (72, 15)]];
const RK3588_DCLK_VOP0_SELECT: usize = 112;
const RK3588_DCLK_SOURCE_SHIFT: u32 = 7;
const RK3588_PORT_DCLK_SHIFTS: [u32; 3] = [RK3588_DCLK_SOURCE_SHIFT, 9, 11];
const RK3588_PORT_DCLK_GATES: [(usize, u32); 3] = [(52, 13), (53, 0), (53, 1)];
const RK3588_DCLK_FROM_HDMI_PHY_0: u32 = 1;
const RK3588_DCLK_FROM_SOURCE: u32 = 0;
const RK3588_DCLK_VOP0_SOURCE_SELECT: usize = 111;
const RK3588_DCLK_SOURCE_FROM_V0PLL: u32 = 2;
const RK3588_DCLK_SOURCE_DIVIDER_MASK: u32 = 0x7f;
const RK3588_DCLK_VOP0_SOURCE_GATE: (usize, u32) = (52, 10);
const RK3588_V0PLL: usize = 0x160;
const RK3588_PLL_MODE: usize = 0x280;
const RK3588_V0PLL_MODE_SHIFT: u32 = 4;
const RK3588_PLL_POWER_DOWN_BIT: u32 = 13;
const RK3588_PLL_STATUS: usize = 0x18;
const RK3588_PLL_LOCKED: u32 = 1 << 15;
const RK3588_PLL_PRE_DIVIDER: u32 = 2;
const RK3588_VCO_LOWEST_HZ: u64 = 2_250_000_000;
const RK3588_VCO_HIGHEST_HZ: u64 = 4_500_000_000;
const RK3588_MOST_POST_SHIFT: u32 = 6;
const RK3588_FRACTION_ONE: u64 = 1 << 16;

/// An RK3588 PLL's setting: the 24 MHz crystal divided by `pre_divider`, multiplied by
/// `multiplier` and `fraction`/65536 (half at most, either way), the oscillator then halved
/// `post_shift` times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rk3588PllSetting {
    pub pre_divider: u32,
    pub multiplier: u32,
    pub fraction: i32,
    pub post_shift: u32,
}

impl Rk3588PllSetting {
    /// The rate it makes, in Hz.
    pub fn hz(&self) -> u64 {
        let reference = REFERENCE_HZ / u64::from(self.pre_divider);
        let whole = reference * u64::from(self.multiplier);
        let part = reference as i64 * i64::from(self.fraction) / RK3588_FRACTION_ONE as i64;
        whole.saturating_add_signed(part) >> self.post_shift
    }
}

/// The setting that makes `hz` with the oscillator between 2.25 and 4.5 GHz, `None` out of
/// reach.
pub fn rk3588_pll_setting(hz: u64) -> Option<Rk3588PllSetting> {
    if hz == 0 {
        return None;
    }
    let post_shift =
        (0..=RK3588_MOST_POST_SHIFT).find(|&shift| hz << shift >= RK3588_VCO_LOWEST_HZ)?;
    let oscillator = hz << post_shift;
    if oscillator > RK3588_VCO_HIGHEST_HZ {
        return None;
    }
    let reference = REFERENCE_HZ / u64::from(RK3588_PLL_PRE_DIVIDER);
    let fraction = oscillator % reference * RK3588_FRACTION_ONE / reference;
    let up = fraction >= RK3588_FRACTION_ONE / 2;
    let whole = match up {
        true => RK3588_FRACTION_ONE,
        false => 0,
    };
    Some(Rk3588PllSetting {
        pre_divider: RK3588_PLL_PRE_DIVIDER,
        multiplier: (oscillator / reference) as u32 + u32::from(up),
        fraction: (fraction as i64 - whole as i64) as i32,
        post_shift,
    })
}

/// Which reset line of an HDMI PHY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rk3588PhyReset {
    Apb,
    Init,
    Common,
    Lanes,
}

/// The RK3588's CRU, through its registers in `regs`.
#[derive(Debug)]
pub struct Rk3588Clocks<R: RegisterIo> {
    pub regs: R,
}

impl<R: RegisterIo> Rk3588Clocks<R> {
    /// Ungates HDMI transmitter `hdmi`'s (0 or 1) and its PHY's clocks and VOP2 port 0's
    /// display clock, and releases the PHY's own resets.
    pub fn ungate_hdmi(&self, hdmi: usize) {
        let hdmi = hdmi.min(1);
        for (gate, bit) in RK3588_HDMI_GATES[hdmi] {
            self.regs
                .write32(RK3588_CLOCK_GATE + 4 * gate, masked(0, 0x1, bit));
        }
        for (register, bit) in RK3588_PHY_RESETS[hdmi] {
            self.regs
                .write32(RK3588_SOFT_RESET + 4 * register, masked(0, 0x1, bit));
        }
    }

    /// Holds (`held`) or releases one of HDMI PHY `phy`'s (0 or 1) reset lines.
    pub fn reset_hdmi_phy(&self, phy: usize, line: Rk3588PhyReset, held: bool) {
        let (block, register, bit) = match (phy.min(1), line) {
            (0, Rk3588PhyReset::Apb) => (0, 72, 5),
            (0, Rk3588PhyReset::Init) => (RK3588_PMU1, 3, 11),
            (0, Rk3588PhyReset::Common) => (RK3588_PMU1, 3, 12),
            (0, Rk3588PhyReset::Lanes) => (RK3588_PMU1, 3, 13),
            (_, Rk3588PhyReset::Apb) => (0, 72, 6),
            (_, Rk3588PhyReset::Init) => (RK3588_PMU1, 3, 15),
            (_, Rk3588PhyReset::Common) => (RK3588_PMU1, 4, 0),
            (_, Rk3588PhyReset::Lanes) => (RK3588_PMU1, 4, 1),
        };
        self.regs.write32(
            block + RK3588_SOFT_RESET + 4 * register,
            masked(u32::from(held), 0x1, bit),
        );
    }

    /// Clocks VOP2 port `port` (0 to 2) from HDMI PHY `phy`'s (0 or 1) PLL.
    pub fn take_display_clock_from_hdmi_phy(&self, port: usize, phy: usize) {
        let port = port.min(2);
        let source = RK3588_DCLK_FROM_HDMI_PHY_0 + phy.min(1) as u32;
        self.regs.write32(
            RK3588_CLOCK_SELECT + 4 * RK3588_DCLK_VOP0_SELECT,
            masked(source, 0x3, RK3588_PORT_DCLK_SHIFTS[port]),
        );
        let (gate, bit) = RK3588_PORT_DCLK_GATES[port];
        self.regs
            .write32(RK3588_CLOCK_GATE + 4 * gate, masked(0, 0x1, bit));
    }

    /// Sets V0PLL to `setting`, slowed to the crystal while it changes: whether it locked
    /// before `keep_waiting` gave up.
    pub fn set_video_pll_0(
        &self,
        setting: &Rk3588PllSetting,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> bool {
        let mode = |value: u32| masked(value, 0x3, RK3588_V0PLL_MODE_SHIFT);
        self.regs.write32(RK3588_PLL_MODE, mode(MODE_SLOW));
        let control = |index: usize| RK3588_V0PLL + 4 * index;
        self.regs
            .write32(control(1), masked(1, 0x1, RK3588_PLL_POWER_DOWN_BIT));
        self.regs
            .write32(control(0), masked(setting.multiplier, 0x3ff, 0));
        self.regs.write32(
            control(1),
            masked(setting.pre_divider, 0x3f, 0) | masked(setting.post_shift, 0x7, 6),
        );
        self.regs.write32(
            control(2),
            masked(setting.fraction as u32 & 0xffff, 0xffff, 0),
        );
        self.regs
            .write32(control(1), masked(0, 0x1, RK3588_PLL_POWER_DOWN_BIT));
        let locked = loop {
            if self.regs.read32(RK3588_V0PLL + RK3588_PLL_STATUS) & RK3588_PLL_LOCKED != 0 {
                break true;
            }
            if !keep_waiting() {
                break false;
            }
            core::hint::spin_loop();
        };
        self.regs.write32(RK3588_PLL_MODE, mode(MODE_NORMAL));
        locked
    }

    /// Clocks VOP2 port 0 from V0PLL, undivided.
    pub fn take_display_clock_from_video_pll_0(&self) {
        self.regs.write32(
            RK3588_CLOCK_SELECT + 4 * RK3588_DCLK_VOP0_SOURCE_SELECT,
            masked(RK3588_DCLK_SOURCE_FROM_V0PLL, 0x3, RK3588_DCLK_SOURCE_SHIFT)
                | masked(0, RK3588_DCLK_SOURCE_DIVIDER_MASK, 0),
        );
        let (gate, bit) = RK3588_DCLK_VOP0_SOURCE_GATE;
        self.regs
            .write32(RK3588_CLOCK_GATE + 4 * gate, masked(0, 0x1, bit));
        self.regs.write32(
            RK3588_CLOCK_SELECT + 4 * RK3588_DCLK_VOP0_SELECT,
            masked(RK3588_DCLK_FROM_SOURCE, 0x3, RK3588_DCLK_SOURCE_SHIFT),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    #[test]
    fn a_pixel_clock_gets_an_oscillator_in_range_and_comes_back_exactly() {
        let full_hd = pll_setting(148_500_000).unwrap();
        assert_eq!((full_hd.postdiv1, full_hd.postdiv2), (3, 2));
        assert_eq!(full_hd.fbdiv, 37);
        assert_eq!(full_hd.hz(), 148_500_000);
        let odd = pll_setting(65_000_000).unwrap();
        assert!(odd.frac != 0);
        assert!(odd.hz().abs_diff(65_000_000) < 2);
        assert_eq!(pll_setting(0), None);
        assert_eq!(pll_setting(4_000_000_000), None);
    }

    #[test]
    fn the_rk3588_video_pll_reaches_a_4k120_display_clock_exactly() {
        let quarter = rk3588_pll_setting(297_000_000).unwrap();
        assert_eq!(
            (quarter.multiplier, quarter.fraction, quarter.post_shift),
            (198, 0, 3)
        );
        assert_eq!(quarter.hz(), 297_000_000);
        let odd = rk3588_pll_setting(533_250_000).unwrap();
        assert_eq!(
            (odd.multiplier, odd.fraction, odd.hz()),
            (356, -32_768, 533_250_000)
        );
        let below_half = rk3588_pll_setting(241_500_000).unwrap();
        assert!((-32_768..32_768).contains(&below_half.fraction));
        assert!(below_half.hz().abs_diff(241_500_000) < 200);
        assert_eq!(rk3588_pll_setting(0), None);
        let regs = FakeRegs::default();
        let locks = [0, RK3588_PLL_LOCKED, RK3588_PLL_LOCKED];
        regs.script_reads(RK3588_V0PLL + RK3588_PLL_STATUS, &locks);
        let clocks = Rk3588Clocks { regs };
        assert!(clocks.set_video_pll_0(&quarter, &mut || true));
        let writes = clocks.regs.writes();
        assert_eq!(writes.first(), Some(&(RK3588_PLL_MODE, 0x3 << 20)));
        assert_eq!(writes.last(), Some(&(RK3588_PLL_MODE, 0x3 << 20 | 1 << 4)));
        assert!(writes.contains(&(RK3588_V0PLL, 0x3ff << 16 | 198)));
        assert!(clocks.set_video_pll_0(&odd, &mut || true));
        let writes = clocks.regs.writes();
        assert!(writes.contains(&(RK3588_V0PLL + 8, 0xffff << 16 | 0x8000)));
    }

    #[test]
    fn an_rk3568_panel_and_an_hdmi_screen_take_their_clocks_from_two_plls() {
        let clocks = Rk3568Clocks {
            cru: FakeRegs::default(),
            pmu_cru: FakeRegs::default(),
        };
        clocks
            .cru
            .script_reads(RK3568_VPLL + 4, &[RK3568_PLL_LOCKED]);
        let setting = pll_setting(74_250_000).unwrap();
        assert!(clocks.set_video_pll(&setting, &mut || false));
        clocks.take_display_clock_from_video_pll(0);
        clocks.take_display_clock_from_hdmi_pll(1);
        let writes = clocks.cru.writes();
        assert_eq!(writes.first(), Some(&(0xc0, 0x3 << 28)));
        assert!(writes.contains(&(0x100 + 4 * 39, 0xff << 16 | 0x3 << 26 | 1 << 10)));
        assert!(writes.contains(&(0x100 + 4 * 40, 0xff << 16 | 0x3 << 26)));
        assert!(clocks.pmu_cru.writes().is_empty());
    }

    #[test]
    fn the_video_pll_changes_while_slowed_and_waits_for_its_lock() {
        let regs = FakeRegs::default();
        regs.script_reads(VPLL + 8, &[0, PLL_LOCKED]);
        let cru = Cru::new(regs);
        let setting = pll_setting(148_500_000).unwrap();
        assert!(cru.set_video_pll(&setting, &mut || true));
        let writes = cru.regs.writes();
        assert_eq!(writes.first(), Some(&(VPLL + 12, 0x3 << 24)));
        assert_eq!(writes.last(), Some(&(VPLL + 12, 0x3 << 24 | 1 << 8)));
        assert!(writes.contains(&(VPLL, 0xfff << 16 | 37)));
    }
}
