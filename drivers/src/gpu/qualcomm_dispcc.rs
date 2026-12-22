//! The display clock controller's clocks for the DisplayPort controllers (#199, #225): on the
//! SDM845, SC7180, SM8150 to SM8250 and SC7280 for DisplayPort controller 0, and on the
//! SC8280XP (both display subsystems) and the Snapdragon X's X1E80100 for DisplayPort
//! controllers 0 to 2 and the eDP controller (controller 3). Each has its AUX clock from the
//! 19.2 MHz crystal, its link clock straight from its PHY's link clock, and its pixel clock
//! divided from its PHY's VCO divider output by an M/N counter; which PHY output a root clock
//! takes is a source number that differs by controller. A root clock generator takes its source
//! and divider (and M, N and D) then applies them on `UPDATE`, which clears once done; a branch
//! clock is switched on in its control register and reports itself running by clearing
//! `CLOCK_OFF`. DSI host 0's byte and pixel clocks come straight from its DSI PHY's PLL, its
//! byte interface clock at half the byte clock, and its escape clock from the crystal (#226).

use crate::io::RegisterIo;

/// The device tree `compatible` strings of the controllers this driver knows.
pub const COMPATIBLE: [&[u8]; 9] = [
    b"qcom,sdm845-dispcc",
    b"qcom,sc7180-dispcc",
    b"qcom,sm8150-dispcc",
    b"qcom,sm8250-dispcc",
    b"qcom,sc7280-dispcc",
    b"qcom,sc8280xp-dispcc0",
    b"qcom,sc8280xp-dispcc1",
    b"qcom,x1e80100-dispcc",
    b"qcom,sc8180x-dispcc",
];

const ROOT_UPDATE: u32 = 1 << 0;
const ROOT_ENABLED: u32 = 1 << 1;
const ROOT_CONFIGURATION: usize = 0x4;
const ROOT_M: usize = 0x8;
const ROOT_N: usize = 0xc;
const ROOT_D: usize = 0x10;
const SOURCE_SHIFT: u32 = 8;
const DUAL_EDGE: u32 = 2 << 12;
const MND_MASK: u32 = 0xffff;
const BRANCH_ENABLED: u32 = 1 << 0;
const CLOCK_OFF: u32 = 1 << 31;

/// Where one chip keeps one DisplayPort controller's clocks, and the source numbers of its
/// PHY's link clock and VCO divider output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DpClocks {
    aux_root: usize,
    link_root: usize,
    pixel_root: usize,
    aux: usize,
    link: usize,
    link_interface: usize,
    pixel: usize,
    link_source: u32,
    pixel_source: u32,
}

const SDM845_DP: DpClocks = DpClocks {
    aux_root: 0x219c,
    link_root: 0x2138,
    pixel_root: 0x216c,
    aux: 0x2054,
    link: 0x2040,
    link_interface: 0x2044,
    pixel: 0x204c,
    link_source: 1,
    pixel_source: 2,
};

const SC7180_DP: DpClocks = DpClocks {
    aux_root: 0x21dc,
    link_root: 0x2178,
    pixel_root: 0x21ac,
    aux: 0x2054,
    link: 0x2040,
    link_interface: 0x2044,
    pixel: 0x204c,
    link_source: 1,
    pixel_source: 2,
};

const SC7280_DP: DpClocks = DpClocks {
    aux_root: 0x1158,
    link_root: 0x110c,
    pixel_root: 0x1140,
    aux: 0x104c,
    link: 0x103c,
    link_interface: 0x1040,
    pixel: 0x1048,
    link_source: 1,
    pixel_source: 2,
};

const SC8280XP: [DpClocks; 4] = [
    DpClocks {
        aux_root: 0x2238,
        link_root: 0x21a4,
        pixel_root: 0x21d8,
        aux: 0x206c,
        link: 0x205c,
        link_interface: 0x2060,
        pixel: 0x2070,
        link_source: 1,
        pixel_source: 2,
    },
    DpClocks {
        aux_root: 0x22d0,
        link_root: 0x2268,
        pixel_root: 0x2250,
        aux: 0x20a0,
        link: 0x2084,
        link_interface: 0x2088,
        pixel: 0x2078,
        link_source: 2,
        pixel_source: 4,
    },
    DpClocks {
        aux_root: 0x22e8,
        link_root: 0x2284,
        pixel_root: 0x2208,
        aux: 0x20a4,
        link: 0x2090,
        link_interface: 0x2094,
        pixel: 0x207c,
        link_source: 3,
        pixel_source: 6,
    },
    DpClocks {
        aux_root: 0x234c,
        link_root: 0x2318,
        pixel_root: 0x2300,
        aux: 0x20b8,
        link: 0x20ac,
        link_interface: 0x20b0,
        pixel: 0x20a8,
        link_source: 4,
        pixel_source: 3,
    },
];

const X1E80100: [DpClocks; 4] = [
    DpClocks {
        aux_root: 0x81c0,
        link_root: 0x8174,
        pixel_root: 0x8190,
        aux: 0x8058,
        link: 0x8040,
        link_interface: 0x8048,
        pixel: 0x8050,
        link_source: 1,
        pixel_source: 2,
    },
    DpClocks {
        aux_root: 0x8224,
        link_root: 0x8208,
        pixel_root: 0x81d8,
        aux: 0x8074,
        link: 0x8064,
        link_interface: 0x806c,
        pixel: 0x805c,
        link_source: 2,
        pixel_source: 4,
    },
    DpClocks {
        aux_root: 0x8288,
        link_root: 0x823c,
        pixel_root: 0x8258,
        aux: 0x8090,
        link: 0x8080,
        link_interface: 0x8084,
        pixel: 0x8078,
        link_source: 3,
        pixel_source: 6,
    },
    DpClocks {
        aux_root: 0x82d4,
        link_root: 0x82b8,
        pixel_root: 0x82a0,
        aux: 0x80a0,
        link: 0x8098,
        link_interface: 0x809c,
        pixel: 0x8094,
        link_source: 4,
        pixel_source: 3,
    },
];

impl DpClocks {
    /// The clocks of DisplayPort controller `controller` (0 to 3) under the display clock
    /// controller with `compatible`.
    pub fn of(compatible: &[u8], controller: usize) -> Option<Self> {
        match (compatible, controller) {
            (b"qcom,sdm845-dispcc", 0) => Some(SDM845_DP),
            (
                b"qcom,sc7180-dispcc"
                | b"qcom,sm8150-dispcc"
                | b"qcom,sm8250-dispcc"
                | b"qcom,sc8180x-dispcc",
                0,
            ) => Some(SC7180_DP),
            (b"qcom,sc7280-dispcc", 0) => Some(SC7280_DP),
            (b"qcom,sc8280xp-dispcc0" | b"qcom,sc8280xp-dispcc1", _) => {
                SC8280XP.get(controller).copied()
            }
            (b"qcom,x1e80100-dispcc", _) => X1E80100.get(controller).copied(),
            _ => None,
        }
    }
}

/// The controller, through its registers in `regs`, with the chip's clock places.
#[derive(Debug)]
pub struct DisplayClocks<R: RegisterIo> {
    pub regs: R,
    pub places: DpClocks,
}

fn wait<R: RegisterIo>(
    regs: &R,
    done: &dyn Fn(&R) -> bool,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    loop {
        if done(regs) {
            return true;
        }
        if !keep_waiting() {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn apply<R: RegisterIo>(regs: &R, root: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
    let command = regs.read32(root);
    regs.write32(root, command | ROOT_UPDATE | ROOT_ENABLED);
    wait(
        regs,
        &|regs| regs.read32(root) & ROOT_UPDATE == 0,
        keep_waiting,
    )
}

fn branch<R: RegisterIo>(
    regs: &R,
    register: usize,
    keep_waiting: &mut dyn FnMut() -> bool,
) -> bool {
    let value = regs.read32(register);
    regs.write32(register, value | BRANCH_ENABLED);
    wait(
        regs,
        &|regs| regs.read32(register) & CLOCK_OFF == 0,
        keep_waiting,
    )
}

impl<R: RegisterIo> DisplayClocks<R> {
    fn apply(&self, root: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        apply(&self.regs, root, keep_waiting)
    }

    fn branch(&self, register: usize, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        branch(&self.regs, register, keep_waiting)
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
        self.regs.write32(
            link + ROOT_CONFIGURATION,
            self.places.link_source << SOURCE_SHIFT,
        );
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
        let mut configuration = self.places.pixel_source << SOURCE_SHIFT;
        if m != n {
            configuration |= DUAL_EDGE;
        }
        self.regs.write32(pixel + ROOT_CONFIGURATION, configuration);
        self.apply(pixel, keep_waiting)
            && [
                self.places.link,
                self.places.link_interface,
                self.places.pixel,
            ]
            .into_iter()
            .all(|branch| self.branch(branch, keep_waiting))
    }
}

impl<R: RegisterIo> DisplayClocks<R> {
    /// Whether the link clock runs, without which the controller's link registers do not answer.
    pub fn stream_runs(&self) -> bool {
        self.regs.read32(self.places.link) & (BRANCH_ENABLED | CLOCK_OFF) == BRANCH_ENABLED
    }

    /// Stops the pixel and link clocks; the AUX clock runs on, for the next sink.
    pub fn stop_stream(&self) {
        let places = &self.places;
        for branch in [places.pixel, places.link_interface, places.link] {
            let value = self.regs.read32(branch);
            self.regs.write32(branch, value & !BRANCH_ENABLED);
        }
        for root in [places.pixel_root, places.link_root] {
            let command = self.regs.read32(root);
            self.regs
                .write32(root, command & !(ROOT_ENABLED | ROOT_UPDATE));
        }
    }
}

/// Where one chip keeps DSI host 0's byte, byte interface, pixel and escape clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DsiClockPlaces {
    byte_root: usize,
    byte_interface_divider: usize,
    pixel_root: usize,
    escape_root: usize,
    byte: usize,
    byte_interface: usize,
    pixel: usize,
    escape: usize,
}

const SDM845_DSI: DsiClockPlaces = DsiClockPlaces {
    byte_root: 0x20d0,
    byte_interface_divider: 0x20e8,
    pixel_root: 0x2058,
    escape_root: 0x2108,
    byte: 0x2028,
    byte_interface: 0x202c,
    pixel: 0x2004,
    escape: 0x2038,
};

const SC7180_DSI: DsiClockPlaces = DsiClockPlaces {
    byte_root: 0x2110,
    byte_interface_divider: 0x2128,
    pixel_root: 0x2098,
    escape_root: 0x2148,
    byte: 0x2028,
    byte_interface: 0x202c,
    pixel: 0x2004,
    escape: 0x2038,
};

const SC7280_DSI: DsiClockPlaces = DsiClockPlaces {
    byte_root: 0x10d8,
    byte_interface_divider: 0x10f0,
    pixel_root: 0x1078,
    escape_root: 0x10f4,
    byte: 0x1030,
    byte_interface: 0x1034,
    pixel: 0x1010,
    escape: 0x1038,
};

const SDM845_DSI_1: DsiClockPlaces = DsiClockPlaces {
    byte_root: 0x20ec,
    byte_interface_divider: 0x2104,
    pixel_root: 0x2070,
    escape_root: 0x2120,
    byte: 0x2030,
    byte_interface: 0x2034,
    pixel: 0x2008,
    escape: 0x203c,
};

const SM8150_DSI_1: DsiClockPlaces = DsiClockPlaces {
    byte_root: 0x212c,
    byte_interface_divider: 0x2144,
    pixel_root: 0x20b0,
    escape_root: 0x2160,
    byte: 0x2030,
    byte_interface: 0x2034,
    pixel: 0x2008,
    escape: 0x203c,
};

const FROM_DSI_PHY: u32 = 1;
const HALVED: u32 = 1;

impl DsiClockPlaces {
    /// The DSI 0 clocks of the display clock controller with `compatible`.
    pub fn of(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"qcom,sdm845-dispcc" => Some(SDM845_DSI),
            b"qcom,sc7180-dispcc" | b"qcom,sm8150-dispcc" | b"qcom,sm8250-dispcc" => {
                Some(SC7180_DSI)
            }
            b"qcom,sc7280-dispcc" => Some(SC7280_DSI),
            _ => None,
        }
    }

    /// The DSI 1 clocks of the display clock controller with `compatible`, for a panel bonded
    /// to both hosts (#232): run, like DSI 0's, from DSI 0's PHY.
    pub fn second_of(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"qcom,sdm845-dispcc" => Some(SDM845_DSI_1),
            b"qcom,sm8150-dispcc" | b"qcom,sm8250-dispcc" => Some(SM8150_DSI_1),
            _ => None,
        }
    }
}

/// DSI host 0's clocks, through the controller's registers in `regs`.
#[derive(Debug)]
pub struct DsiClocks<R: RegisterIo> {
    pub regs: R,
    pub places: DsiClockPlaces,
}

impl<R: RegisterIo> DsiClocks<R> {
    /// Runs the escape clock from the crystal, the byte and pixel clocks straight from the DSI
    /// PHY's PLL (which must run) and the byte interface clock at half the byte clock: whether
    /// every clock came up before `keep_waiting` gave up.
    pub fn start(&self, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let places = self.places;
        for (root, source) in [
            (places.escape_root, 0),
            (places.byte_root, FROM_DSI_PHY),
            (places.pixel_root, FROM_DSI_PHY),
        ] {
            self.regs
                .write32(root + ROOT_CONFIGURATION, source << SOURCE_SHIFT);
            if !apply(&self.regs, root, keep_waiting) {
                return false;
            }
        }
        self.regs.write32(places.byte_interface_divider, HALVED);
        [
            places.byte,
            places.byte_interface,
            places.pixel,
            places.escape,
        ]
        .into_iter()
        .all(|clock| branch(&self.regs, clock, keep_waiting))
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
            places: DpClocks::of(b"qcom,x1e80100-dispcc", 3).unwrap(),
        };
        assert!(clocks.start_stream(1_350_000, 337_500, &mut || false));
        let writes = clocks.regs.writes();
        assert!(writes.contains(&(0x82b8 + ROOT_CONFIGURATION, 4 << 8)));
        assert!(writes.contains(&(0x82a0 + ROOT_M, 1)));
        assert!(writes.contains(&(0x82a0 + ROOT_N, !3u32 & 0xffff)));
        assert!(writes.contains(&(0x82a0 + ROOT_CONFIGURATION, 3 << 8 | DUAL_EDGE)));
        assert!(writes.contains(&(0x8094, BRANCH_ENABLED)));
    }

    #[test]
    fn snapdragon_x_s_second_display_port_takes_its_own_phy_s_clocks() {
        let clocks = DisplayClocks {
            regs: FakeRegs::default(),
            places: DpClocks::of(b"qcom,x1e80100-dispcc", 1).unwrap(),
        };
        assert!(clocks.start_stream(810_000, 148_500, &mut || false));
        let writes = clocks.regs.writes();
        assert!(writes.contains(&(0x8208 + ROOT_CONFIGURATION, 2 << 8)));
        assert!(writes.contains(&(0x81d8 + ROOT_CONFIGURATION, 4 << 8 | DUAL_EDGE)));
        assert_eq!(DpClocks::of(b"qcom,sc7180-dispcc", 1), None);
        assert_eq!(DpClocks::of(b"qcom,sm8250-dispcc", 0), Some(SC7180_DP));
    }

    #[test]
    fn a_stopped_stream_keeps_only_the_aux_clock() {
        let clocks = DisplayClocks {
            regs: FakeRegs::default(),
            places: SC7180_DP,
        };
        assert!(!clocks.stream_runs());
        clocks.regs.script_reads(
            SC7180_DP.link,
            &[BRANCH_ENABLED, BRANCH_ENABLED | CLOCK_OFF],
        );
        assert!(clocks.stream_runs());
        assert!(!clocks.stream_runs());
        clocks.regs.script_reads(SC7180_DP.link, &[BRANCH_ENABLED]);
        clocks
            .regs
            .script_reads(SC7180_DP.link_root, &[ROOT_ENABLED]);
        clocks.stop_stream();
        let writes = clocks.regs.writes();
        assert!(writes.contains(&(SC7180_DP.link, 0)));
        assert!(writes.contains(&(SC7180_DP.link_root, 0)));
        assert!(!writes.iter().any(|&(at, _)| at == SC7180_DP.aux));
    }

    #[test]
    fn dsi_0_takes_its_byte_and_pixel_clocks_from_the_phy() {
        let clocks = DsiClocks {
            regs: FakeRegs::default(),
            places: DsiClockPlaces::of(b"qcom,sc7180-dispcc").unwrap(),
        };
        assert!(clocks.start(&mut || false));
        let writes = clocks.regs.writes();
        assert!(writes.contains(&(0x2110 + ROOT_CONFIGURATION, 1 << 8)));
        assert!(writes.contains(&(0x2098 + ROOT_CONFIGURATION, 1 << 8)));
        assert!(writes.contains(&(0x2148 + ROOT_CONFIGURATION, 0)));
        assert!(writes.contains(&(0x2128, 1)));
        assert!(writes.contains(&(0x2004, BRANCH_ENABLED)));
        assert_eq!(DsiClockPlaces::of(b"qcom,x1e80100-dispcc"), None);
    }
}
