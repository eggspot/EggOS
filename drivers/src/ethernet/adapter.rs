//! Any wired adapter these drivers take, behind one type (#192): which driver a PCI function's
//! ids name, starting it, and the calls a network stack makes. The `ethernet` driver module
//! drives adapters through it, and [`MODULE_MATCHES`] is what the module index says that
//! module takes.

use super::{Error, WakeOnLan, e1000, igc, ixgbe, realtek, rtl8139};
use crate::dma::DmaMemory;
use crate::io::RegisterIo;
use crate::module::index::ModuleMatch;

const INTEL: u16 = 0x8086;
const REALTEK: u16 = 0x10ec;

/// The devices the `ethernet` module takes: Ethernet controllers (PCI class 02h, subclass 00h).
pub const MODULE_MATCHES: &[ModuleMatch<'static>] = &[ModuleMatch::PciClass {
    class: 0x02,
    subclass: 0x00,
}];

/// The driver a PCI function's ids name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    E1000(e1000::Family),
    Igc(igc::Family),
    Ixgbe,
    Realtek(realtek::Generation),
    Rtl8139,
}

/// The driver for vendor `vendor`'s device `device`, if one takes it.
pub fn kind_of(vendor: u16, device: u16) -> Option<Kind> {
    match vendor {
        INTEL if igc::is_igc(device) => Some(Kind::Igc(igc::Family::Igc)),
        INTEL if igc::is_igb(device) => Some(Kind::Igc(igc::Family::Igb)),
        INTEL if ixgbe::is_ixgbe(device) => Some(Kind::Ixgbe),
        INTEL => e1000::family_of(device).map(Kind::E1000),
        REALTEK if rtl8139::is_rtl8139(device) => Some(Kind::Rtl8139),
        REALTEK => realtek::generation_of(device).map(Kind::Realtek),
        _ => None,
    }
}

/// A started adapter.
#[derive(Debug)]
pub enum Adapter<R: RegisterIo, M: DmaMemory> {
    E1000(e1000::E1000<R, M>),
    Igc(igc::Igc<R, M>),
    Ixgbe(ixgbe::Ixgbe<R, M>),
    Realtek(realtek::Realtek<R, M>),
    Rtl8139(rtl8139::Rtl8139<R, M>),
}

impl<R: RegisterIo, M: DmaMemory> Adapter<R, M> {
    /// Resets and starts the `kind` adapter at `regs` with its rings in `memory`
    /// ([`super::MEMORY_BYTES`]); on failure `memory` is handed back.
    pub fn start(
        kind: Kind,
        regs: R,
        memory: M,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<Self, (Error, M)> {
        Ok(match kind {
            Kind::E1000(family) => {
                Self::E1000(e1000::E1000::new(regs, memory, family, keep_waiting)?)
            }
            Kind::Igc(family) => Self::Igc(igc::Igc::new(regs, memory, family, keep_waiting)?),
            Kind::Ixgbe => Self::Ixgbe(ixgbe::Ixgbe::new(regs, memory, keep_waiting)?),
            Kind::Realtek(generation) => {
                Self::Realtek(realtek::Realtek::new(regs, memory, generation, keep_waiting)?)
            }
            Kind::Rtl8139 => Self::Rtl8139(rtl8139::Rtl8139::new(regs, memory, keep_waiting)?),
        })
    }

    pub fn mac(&self) -> [u8; 6] {
        match self {
            Self::E1000(adapter) => adapter.mac(),
            Self::Igc(adapter) => adapter.mac(),
            Self::Ixgbe(adapter) => adapter.mac(),
            Self::Realtek(adapter) => adapter.mac(),
            Self::Rtl8139(adapter) => adapter.mac(),
        }
    }

    pub fn is_link_up(&self) -> bool {
        match self {
            Self::E1000(adapter) => adapter.is_link_up(),
            Self::Igc(adapter) => adapter.is_link_up(),
            Self::Ixgbe(adapter) => adapter.is_link_up(),
            Self::Realtek(adapter) => adapter.is_link_up(),
            Self::Rtl8139(adapter) => adapter.is_link_up(),
        }
    }

    /// Copies the next received frame into `frame`; its bytes.
    pub fn receive(&mut self, frame: &mut [u8]) -> Option<usize> {
        match self {
            Self::E1000(adapter) => adapter.receive(frame),
            Self::Igc(adapter) => adapter.receive(frame),
            Self::Ixgbe(adapter) => adapter.receive(frame),
            Self::Realtek(adapter) => adapter.receive(frame),
            Self::Rtl8139(adapter) => adapter.receive(frame),
        }
    }

    /// Whether its driver takes frames past the standard MTU's.
    pub fn takes_jumbo_frames(&self) -> bool {
        matches!(self, Self::E1000(_) | Self::Igc(_) | Self::Ixgbe(_))
    }

    /// Takes frames up to `bytes` long.
    pub fn set_max_frame(&mut self, bytes: usize) -> Result<(), Error> {
        match self {
            Self::E1000(adapter) => adapter.set_max_frame(bytes),
            Self::Igc(adapter) => adapter.set_max_frame(bytes),
            Self::Ixgbe(adapter) => adapter.set_max_frame(bytes),
            Self::Realtek(adapter) => adapter.set_max_frame(bytes),
            Self::Rtl8139(adapter) => adapter.set_max_frame(bytes),
        }
    }

    /// Wakes the machine on `wake`, or not.
    pub fn set_wake_on_lan(&mut self, wake: WakeOnLan) {
        match self {
            Self::E1000(adapter) => adapter.set_wake_on_lan(wake),
            Self::Igc(adapter) => adapter.set_wake_on_lan(wake),
            Self::Ixgbe(adapter) => adapter.set_wake_on_lan(wake),
            Self::Realtek(adapter) => adapter.set_wake_on_lan(wake),
            Self::Rtl8139(adapter) => adapter.set_wake_on_lan(wake),
        }
    }

    /// Lets the E1000 family interrupt on received frames.
    pub fn enable_interrupts(&mut self) -> bool {
        match self {
            Self::E1000(adapter) => {
                adapter.enable_interrupts();
                true
            }
            _ => false,
        }
    }

    pub fn transmit(&mut self, frame: &[u8]) -> Result<(), Error> {
        match self {
            Self::E1000(adapter) => adapter.transmit(frame),
            Self::Igc(adapter) => adapter.transmit(frame),
            Self::Ixgbe(adapter) => adapter.transmit(frame),
            Self::Realtek(adapter) => adapter.transmit(frame),
            Self::Rtl8139(adapter) => adapter.transmit(frame),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intel_and_realtek_ids_name_their_drivers() {
        assert_eq!(kind_of(REALTEK, 0x8139), Some(Kind::Rtl8139));
        assert_eq!(kind_of(0x1af4, 0x1000), None);
        assert!(matches!(kind_of(INTEL, 0x100e), Some(Kind::E1000(_))));
    }
}
