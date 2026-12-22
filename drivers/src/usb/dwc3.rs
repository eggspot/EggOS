//! Synopsys DesignWare USB3 controllers (DWC3) in the chips that wrap one (#239): the core's
//! set-up, its two roles, and the glue block Qualcomm puts around it. As a host the core is
//! an xHCI controller at the start of its registers, which [`super::xhci`] drives; as a device
//! [`super::dwc3_device`] drives it.

use crate::io::RegisterIo;

const GLOBAL_CONTROL: usize = 0xc110;
const CLOCK_GATING_OFF: u32 = 1 << 0;
const SCRAMBLING_OFF: u32 = 1 << 3;
const SCALE_DOWN: u32 = 0x3 << 4;
const CORE_RESET: u32 = 1 << 11;
const ROLE: u32 = 0x3 << 12;
const ROLE_SHIFT: u32 = 12;
const USER_CONTROL_1: usize = 0xc11c;
const PARK_MODE_OFF_SUPER_SPEED: u32 = 1 << 17;
const IDENTITY: usize = 0xc120;
const IDENTITY_USB3: u32 = 0x5533;
const IDENTITY_USB31: u32 = 0x3331;
const IDENTITY_USB32: u32 = 0x3332;
const USB2_PHY: usize = 0xc200;
const USB2_PHY_SUSPENDS: u32 = 1 << 6;
const USB2_PHY_SLEEPS: u32 = 1 << 8;
const USB2_PHY_FREE_CLOCK: u32 = 1 << 30;
const USB3_PHY: usize = 0xc2c0;
const USB3_PHY_SUSPENDS: u32 = 1 << 17;
const USB3_PHY_RESET: u32 = 1 << 31;
const USB2_PHY_RESET: u32 = 1 << 31;

pub(super) const DEVICE_CONTROL: usize = 0xc704;
pub(super) const DEVICE_RESET: u32 = 1 << 30;

/// The bytes of a core's register block.
pub const REGISTER_BYTES: usize = 0xcd00;

/// Which end of the cable a port is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Device,
}

/// What the chip's makers say of how the core sits in it, from the device tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Quirks {
    /// `snps,dis_u2_susphy_quirk`: the USB 2 PHY must not be suspended.
    pub keep_usb2_phy_awake: bool,
    /// `snps,dis_u3_susphy_quirk`: nor the USB3 PHY.
    pub keep_usb3_phy_awake: bool,
    /// `snps,dis_enblslpm_quirk`: the USB 2 PHY must not sleep between transfers.
    pub no_usb2_phy_sleep: bool,
    /// `snps,dis-u2-freeclk-exists-quirk`: the USB 2 PHY has no free-running clock.
    pub no_free_clock: bool,
    /// `snps,parkmode-disable-ss-quirk`.
    pub no_park_mode: bool,
}

/// A controller's core, through its registers in `regs`, with `ports` root ports.
#[derive(Debug)]
pub struct Dwc3<R: RegisterIo> {
    pub regs: R,
    pub ports: usize,
    pub quirks: Quirks,
}

impl<R: RegisterIo> Dwc3<R> {
    fn update(&self, register: usize, clear: u32, set: u32) {
        let value = self.regs.read32(register);
        self.regs.write32(register, (value & !clear) | set);
    }

    /// Whether a DWC3 core answers: its clocks run and it is out of reset.
    pub fn answers(&self) -> bool {
        matches!(
            self.regs.read32(IDENTITY) >> 16,
            IDENTITY_USB3 | IDENTITY_USB31 | IDENTITY_USB32
        )
    }

    /// The role the core has, when it has one.
    pub fn role(&self) -> Option<Role> {
        match (self.regs.read32(GLOBAL_CONTROL) & ROLE) >> ROLE_SHIFT {
            1 => Some(Role::Host),
            2 => Some(Role::Device),
            _ => None,
        }
    }

    fn set_up_phys(&self, role: Role) {
        let usb2_suspends = role == Role::Host && !self.quirks.keep_usb2_phy_awake;
        let usb3_suspends = role == Role::Host && !self.quirks.keep_usb3_phy_awake;
        let mut usb2 = 0;
        if usb2_suspends {
            usb2 |= USB2_PHY_SUSPENDS;
        }
        if role == Role::Host && !self.quirks.no_usb2_phy_sleep {
            usb2 |= USB2_PHY_SLEEPS;
        }
        if !self.quirks.no_free_clock {
            usb2 |= USB2_PHY_FREE_CLOCK;
        }
        let usb3 = if usb3_suspends { USB3_PHY_SUSPENDS } else { 0 };
        for port in 0..self.ports {
            self.update(
                USB2_PHY + port * 4,
                USB2_PHY_SUSPENDS | USB2_PHY_SLEEPS | USB2_PHY_FREE_CLOCK,
                usb2,
            );
            self.update(USB3_PHY + port * 4, USB3_PHY_SUSPENDS, usb3);
        }
    }

    fn reset_phy_interfaces(&self, held: bool) {
        let set = |bit: u32| if held { bit } else { 0 };
        for port in 0..self.ports {
            self.update(USB3_PHY + port * 4, USB3_PHY_RESET, set(USB3_PHY_RESET));
            self.update(USB2_PHY + port * 4, USB2_PHY_RESET, set(USB2_PHY_RESET));
        }
    }

    /// Gives the core `role`, its PHYs running: resets it, sets it up and selects the role.
    /// `pause` waits the microseconds it is given. A host's xHCI registers may be driven from
    /// then on; a device is not on the bus before [`super::dwc3_device`] connects it.
    pub fn take_role(&self, role: Role, pause: &mut dyn FnMut(u32)) {
        self.update(GLOBAL_CONTROL, 0, CORE_RESET);
        self.reset_phy_interfaces(true);
        pause(100_000);
        self.reset_phy_interfaces(false);
        pause(100_000);
        self.update(GLOBAL_CONTROL, CORE_RESET, 0);
        self.set_up_phys(role);
        if self.quirks.no_park_mode {
            self.update(USER_CONTROL_1, 0, PARK_MODE_OFF_SUPER_SPEED);
        }
        let selected = match role {
            Role::Host => 1,
            Role::Device => 2,
        };
        self.update(
            GLOBAL_CONTROL,
            CLOCK_GATING_OFF | SCRAMBLING_OFF | SCALE_DOWN | ROLE,
            selected << ROLE_SHIFT,
        );
    }
}

const GENERAL_CONFIGURATION: usize = 0x08;
const UTMI_AS_PIPE_CLOCK: u32 = 1 << 0;
const PHY_STATUS_BY_SOFTWARE: u32 = 1 << 3;
const PIPE_CLOCK_OFF: u32 = 1 << 8;
const HIGH_SPEED_CONTROL: usize = 0x10;
const VBUS_VALID: u32 = 1 << 20;
const SESSION_VALID: u32 = 1 << 28;
const SUPER_SPEED_CONTROL: usize = 0x30;
const LANE_POWER_PRESENT: u32 = 1 << 24;

/// The block Qualcomm wraps the core in, through its registers in `regs`.
#[derive(Debug)]
pub struct QualcommGlue<R: RegisterIo> {
    pub regs: R,
}

impl<R: RegisterIo> QualcommGlue<R> {
    fn update(&self, register: usize, clear: u32, set: u32) {
        let value = self.regs.read32(register);
        self.regs.write32(register, (value & !clear) | set);
        let _ = self.regs.read32(register);
    }

    /// Lets the core run without a USB3 PHY's pipe clock, from the USB 2 PHY's.
    pub fn run_from_usb2_clock(&self, pause: &mut dyn FnMut(u32)) {
        self.update(GENERAL_CONFIGURATION, 0, PIPE_CLOCK_OFF);
        pause(100);
        self.update(
            GENERAL_CONFIGURATION,
            0,
            UTMI_AS_PIPE_CLOCK | PHY_STATUS_BY_SOFTWARE,
        );
        pause(100);
        self.update(GENERAL_CONFIGURATION, PIPE_CLOCK_OFF, 0);
    }

    /// Tells a core in device role that the cable's host powers the bus, or no longer does.
    pub fn set_bus_powered(&self, powered: bool) {
        let bits = |bits: u32| if powered { bits } else { 0 };
        self.update(
            SUPER_SPEED_CONTROL,
            LANE_POWER_PRESENT,
            bits(LANE_POWER_PRESENT),
        );
        self.update(
            HIGH_SPEED_CONTROL,
            VBUS_VALID | SESSION_VALID,
            bits(VBUS_VALID | SESSION_VALID),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::fake::FakeRegs;

    fn core(ports: usize, quirks: Quirks) -> Dwc3<FakeRegs> {
        Dwc3 {
            regs: FakeRegs::default(),
            ports,
            quirks,
        }
    }

    #[test]
    fn a_host_is_selected_after_the_core_left_reset() {
        let core = core(2, Quirks::default());
        core.take_role(Role::Host, &mut |_| ());
        let writes = core.regs.writes();
        assert_eq!(writes.first(), Some(&(GLOBAL_CONTROL, CORE_RESET)));
        assert_eq!(writes.last(), Some(&(GLOBAL_CONTROL, 1 << ROLE_SHIFT)));
        assert!(writes.contains(&(
            USB2_PHY + 4,
            USB2_PHY_SUSPENDS | USB2_PHY_SLEEPS | USB2_PHY_FREE_CLOCK
        )));
    }

    #[test]
    fn a_device_never_lets_its_phys_sleep() {
        let core = core(1, Quirks::default());
        core.take_role(Role::Device, &mut |_| ());
        let writes = core.regs.writes();
        assert!(writes.contains(&(USB2_PHY, USB2_PHY_FREE_CLOCK)));
        assert_eq!(writes.last(), Some(&(GLOBAL_CONTROL, 2 << ROLE_SHIFT)));
    }

    #[test]
    fn a_core_is_known_by_its_identity() {
        let core = core(1, Quirks::default());
        core.regs
            .script_reads(IDENTITY, &[0x5533_300a, 0x3331_3230, 0xffff_ffff]);
        assert!(core.answers());
        assert!(core.answers());
        assert!(!core.answers());
    }

    #[test]
    fn the_glue_reports_the_hosts_power() {
        let glue = QualcommGlue {
            regs: FakeRegs::default(),
        };
        glue.set_bus_powered(true);
        assert_eq!(
            glue.regs.writes(),
            [
                (SUPER_SPEED_CONTROL, LANE_POWER_PRESENT),
                (HIGH_SPEED_CONTROL, VBUS_VALID | SESSION_VALID)
            ]
        );
    }
}
