//! The SuperSpeed USB PHYs of Qualcomm Snapdragon chips (#239): the USB half of the PHY that
//! USB3 and DisplayPort share behind a USB-C port of the SC8280XP and the X1E80100, the
//! single-lane PHYs behind their other ports, and the MSM8996's. The shared PHY's
//! common block is the one [`crate::gpu::qualcomm_qmp_dp`] drives for DisplayPort: whichever
//! half starts second joins the first without resetting it.

use super::usb3_phy_tables as tables;
use crate::gpu::qualcomm_qmp_dp::{
    DP_MODE, DP_RESET, PHY_MODE, PORT_SELECT_BY_SOFTWARE, PORT_SELECT_REVERSED, POWER_DOWN_CONTROL,
    RESET_OVERRIDE, SOFTWARE_POWER_DOWN, SOFTWARE_RESET, SWI_CONTROL, TYPEC_CONTROL, USB3_MODE,
    USB3_RESET,
};
use crate::io::RegisterIo;

/// A PHY's settings: offsets in each of its blocks and their values.
#[derive(Debug)]
pub(super) struct Settings {
    pub(super) serdes: &'static [(usize, u32)],
    pub(super) transmitter: &'static [(usize, u32)],
    pub(super) receiver: &'static [(usize, u32)],
    pub(super) coding: &'static [(usize, u32)],
    pub(super) coding_usb: &'static [(usize, u32)],
}

struct Layout {
    serdes: usize,
    transmitters: &'static [usize],
    receivers: &'static [usize],
    coding: usize,
    coding_usb: usize,
    status: usize,
    power_down: usize,
    start: usize,
}

const COMBO: Layout = Layout {
    serdes: 0x1000,
    transmitters: &[0x400, 0xa00],
    receivers: &[0x600, 0xc00],
    coding: 0x1400,
    coding_usb: 0x1700,
    status: 0x14,
    power_down: 0x40,
    start: 0x44,
};
const SINGLE_LANE: Layout = Layout {
    serdes: 0,
    transmitters: &[0xe00],
    receivers: &[0x1000],
    coding: 0x200,
    coding_usb: 0x1200,
    status: 0x14,
    power_down: 0x40,
    start: 0x44,
};
const MSM8996: Layout = Layout {
    serdes: 0,
    transmitters: &[0x200],
    receivers: &[0x400],
    coding: 0x600,
    coding_usb: 0x600,
    status: 0x17c,
    power_down: 0x04,
    start: 0x08,
};

const CODING_RESET: usize = 0x00;
const IN_RESET: u32 = 1 << 0;
const POWERED: u32 = 1 << 0;
const SERDES_AND_CODING_START: u32 = 1 << 1 | 1 << 0;
const NOT_READY: u32 = 1 << 6;
const SWITCHES: u32 = 0x3;

/// Which PHY it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Msm8996,
    Sc8280xpCombo,
    Sc8280xpSingleLane,
    X1e80100Combo,
    X1e80100SingleLane,
}

impl Model {
    /// The PHY with the device tree `compatible` string `compatible`.
    pub fn of_compatible(compatible: &[u8]) -> Option<Self> {
        match compatible {
            b"qcom,msm8996-qmp-usb3-phy" => Some(Self::Msm8996),
            b"qcom,sc8280xp-qmp-usb43dp-phy" => Some(Self::Sc8280xpCombo),
            b"qcom,sc8280xp-qmp-usb3-uni-phy" => Some(Self::Sc8280xpSingleLane),
            b"qcom,x1e80100-qmp-usb3-dp-phy" => Some(Self::X1e80100Combo),
            b"qcom,x1e80100-qmp-usb3-uni-phy" => Some(Self::X1e80100SingleLane),
            _ => None,
        }
    }

    /// Whether DisplayPort shares the PHY, which then sits behind a USB-C port.
    pub fn is_shared(self) -> bool {
        matches!(self, Self::Sc8280xpCombo | Self::X1e80100Combo)
    }

    fn layout(self) -> &'static Layout {
        match self {
            Self::Msm8996 => &MSM8996,
            Self::Sc8280xpSingleLane | Self::X1e80100SingleLane => &SINGLE_LANE,
            Self::Sc8280xpCombo | Self::X1e80100Combo => &COMBO,
        }
    }

    fn settings(self) -> &'static Settings {
        match self {
            Self::Msm8996 => &tables::MSM8996,
            Self::Sc8280xpCombo => &tables::SC8280XP_COMBO,
            Self::Sc8280xpSingleLane => &tables::SC8280XP_PORT,
            Self::X1e80100Combo => &tables::X1E80100_COMBO,
            Self::X1e80100SingleLane => &tables::X1E80100_PORT,
        }
    }
}

/// A SuperSpeed PHY, through its registers in `regs`. `exclusively` runs its argument while
/// DisplayPort's driver leaves the registers both share alone.
#[derive(Debug)]
pub struct Usb3Phy<R: RegisterIo> {
    pub regs: R,
    pub model: Model,
    pub exclusively: fn(&mut dyn FnMut()),
}

impl<R: RegisterIo> Usb3Phy<R> {
    fn set_bits(&self, register: usize, bits: u32) {
        let value = self.regs.read32(register);
        self.regs.write32(register, value | bits);
    }

    fn clear_bits(&self, register: usize, bits: u32) {
        let value = self.regs.read32(register);
        self.regs.write32(register, value & !bits);
    }

    fn write_all(&self, block: usize, settings: &[(usize, u32)]) {
        for &(register, value) in settings {
            self.regs.write32(block + register, value);
        }
    }

    /// Whether DisplayPort runs on the PHY, which must then not be reset as a whole. Its
    /// clocks must run.
    pub fn display_port_runs(&self) -> bool {
        self.model.is_shared()
            && self.regs.read32(POWER_DOWN_CONTROL) & SOFTWARE_POWER_DOWN != 0
            && self.regs.read32(PHY_MODE) & DP_MODE != 0
            && self.regs.read32(RESET_OVERRIDE) & DP_RESET == 0
    }

    /// Whether the shared PHY is set up for a reversed plug.
    pub fn is_reversed(&self) -> bool {
        self.model.is_shared() && self.regs.read32(TYPEC_CONTROL) & PORT_SELECT_REVERSED != 0
    }

    fn take_lanes(&self, reversed: bool) {
        if self.display_port_runs() {
            self.set_bits(RESET_OVERRIDE, USB3_RESET);
            self.regs.write32(PHY_MODE, USB3_MODE | DP_MODE);
            self.clear_bits(RESET_OVERRIDE, USB3_RESET);
            return;
        }
        self.set_bits(POWER_DOWN_CONTROL, SOFTWARE_POWER_DOWN);
        self.set_bits(RESET_OVERRIDE, DP_RESET | USB3_RESET);
        let side = if reversed { PORT_SELECT_REVERSED } else { 0 };
        self.regs
            .write32(TYPEC_CONTROL, PORT_SELECT_BY_SOFTWARE | side);
        self.regs.write32(PHY_MODE, USB3_MODE);
        self.clear_bits(RESET_OVERRIDE, USB3_RESET);
        self.clear_bits(SWI_CONTROL, SWITCHES);
        self.clear_bits(SOFTWARE_RESET, IN_RESET);
    }

    /// Starts USB3 on the PHY, whose supplies, reset and clocks the caller saw to, for a plug
    /// that is `reversed` or not: whether it was ready before `keep_waiting` gave up.
    pub fn start(&self, reversed: bool, keep_waiting: &mut dyn FnMut() -> bool) -> bool {
        let layout = self.model.layout();
        let settings = self.model.settings();
        if self.model.is_shared() {
            (self.exclusively)(&mut || self.take_lanes(reversed));
        }
        self.set_bits(layout.coding + layout.power_down, POWERED);
        self.write_all(layout.serdes, settings.serdes);
        for &transmitter in layout.transmitters {
            self.write_all(transmitter, settings.transmitter);
        }
        for &receiver in layout.receivers {
            self.write_all(receiver, settings.receiver);
        }
        self.write_all(layout.coding, settings.coding);
        self.write_all(layout.coding_usb, settings.coding_usb);
        self.clear_bits(layout.coding + CODING_RESET, IN_RESET);
        self.set_bits(layout.coding + layout.start, SERDES_AND_CODING_START);
        loop {
            if self.regs.read32(layout.coding + layout.status) & NOT_READY == 0 {
                return true;
            }
            if !keep_waiting() {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    /// Stops USB3 on the PHY and leaves a DisplayPort that shares it running.
    pub fn stop(&self) {
        let layout = self.model.layout();
        self.set_bits(layout.coding + CODING_RESET, IN_RESET);
        self.clear_bits(layout.coding + layout.start, SERDES_AND_CODING_START);
        self.clear_bits(layout.coding + layout.power_down, POWERED);
        if self.model.is_shared() {
            (self.exclusively)(&mut || {
                self.set_bits(RESET_OVERRIDE, USB3_RESET);
                self.clear_bits(PHY_MODE, USB3_MODE);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    fn combo() -> Usb3Phy<FakeRegs> {
        Usb3Phy {
            regs: FakeRegs::default(),
            model: Model::X1e80100Combo,
            exclusively: |work| work(),
        }
    }

    #[test]
    fn a_reversed_plug_swaps_the_lanes_and_both_are_set_up() {
        let phy = combo();
        assert!(phy.start(true, &mut || false));
        let writes = phy.regs.writes();
        assert!(writes.contains(&(
            TYPEC_CONTROL,
            PORT_SELECT_BY_SOFTWARE | PORT_SELECT_REVERSED
        )));
        for transmitter in COMBO.transmitters {
            let (register, value) = tables::X1E80100_COMBO.transmitter[0];
            assert!(writes.contains(&(transmitter + register, value)));
        }
        assert_eq!(
            writes.last(),
            Some(&(COMBO.coding + COMBO.start, SERDES_AND_CODING_START))
        );
    }

    #[test]
    fn usb3_joins_a_running_display_port_without_resetting_it() {
        let phy = combo();
        phy.regs
            .script_reads(POWER_DOWN_CONTROL, &[SOFTWARE_POWER_DOWN]);
        phy.regs.script_reads(PHY_MODE, &[DP_MODE]);
        assert!(phy.start(false, &mut || false));
        let writes = phy.regs.writes();
        assert!(writes.contains(&(PHY_MODE, USB3_MODE | DP_MODE)));
        assert!(writes.iter().all(|&(register, value)| {
            register != TYPEC_CONTROL && (register != RESET_OVERRIDE || value & DP_RESET == 0)
        }));
    }

    #[test]
    fn a_phy_that_never_gets_ready_fails() {
        let phy = Usb3Phy {
            regs: FakeRegs::default(),
            model: Model::Msm8996,
            exclusively: |work| work(),
        };
        phy.regs
            .script_reads(MSM8996.coding + MSM8996.status, &[NOT_READY]);
        assert!(!phy.start(false, &mut || false));
    }
}
