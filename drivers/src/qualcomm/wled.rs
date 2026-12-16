//! The WLED backlight of Qualcomm's PMICs (#232), reached over SPMI: WLED4 (PMI8994, PMI8998,
//! PM660L) and WLED5 (PM6150L, PM8150L). Its control block switches the boost module on; its
//! sink block switches each LED string on and sets the brightness, per string on WLED4 (12
//! bits) or for the shared module A on WLED5 (15 bits), latched by toggling the sync bits.

use super::spmi::{PmicArbiter, SpmiError};
use crate::io::RegisterIo;

/// The device tree `compatible` strings of the WLEDs, with their generation (4 or 5).
pub const COMPATIBLE: [(&[u8], u8); 6] = [
    (b"qcom,pmi8950-wled", 4),
    (b"qcom,pmi8994-wled", 4),
    (b"qcom,pmi8998-wled", 4),
    (b"qcom,pm660l-wled", 4),
    (b"qcom,pm6150l-wled", 5),
    (b"qcom,pm8150l-wled", 5),
];

const MODULE_ENABLE: u16 = 0x46;
const ENABLED: u8 = 1 << 7;
const CURRENT_SINK: u16 = 0x46;
const CURRENT_SINK_SHIFT: u8 = 4;
const WLED4_SYNC: u16 = 0x47;
const WLED4_STRING_ENABLE: u16 = 0x50;
const WLED4_STRING_BRIGHTNESS: u16 = 0x57;
const STRING_STRIDE: u16 = 0x10;
const WLED4_MAXIMUM: u16 = 0xfff;
const WLED5_MODULE_A_ENABLE: u16 = 0x50;
const WLED5_MODULE_A_SOURCE: u16 = 0x51;
const WLED5_MODULE_A_WIDTH: u16 = 0x52;
const WIDTH_15_BITS: u8 = 1;
const WLED5_MODULE_A_BRIGHTNESS: u16 = 0x53;
const WLED5_SYNC: u16 = 0x65;
const WLED5_SYNC_MODULE_A: u8 = 1 << 0;
const WLED5_SYNC_MASK: u8 = 0x3;
const WLED5_STRING_SOURCE: u16 = 0x73;
const WLED5_MAXIMUM: u16 = 0x7fff;

/// A WLED: its PMIC's SPMI slave, its control and sink blocks' addresses (the node's `reg`),
/// its generation and the strings wired (`qcom,enabled-strings`, a bit each).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wled {
    pub slave: u8,
    pub control: u16,
    pub sink: u16,
    pub generation: u8,
    pub strings: u8,
}

impl Wled {
    /// The brightest value it takes.
    pub fn maximum(&self) -> u16 {
        match self.generation {
            5 => WLED5_MAXIMUM,
            _ => WLED4_MAXIMUM,
        }
    }

    fn wired(&self) -> impl Iterator<Item = u16> + '_ {
        (0..4u16).filter(|string| self.strings & (1 << string) != 0)
    }

    fn sync<R: RegisterIo>(
        &self,
        arbiter: &PmicArbiter<R>,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), SpmiError> {
        let (register, bits) = match self.generation {
            5 => (WLED5_SYNC, (WLED5_SYNC_MASK, WLED5_SYNC_MODULE_A)),
            _ => (WLED4_SYNC, (self.strings, self.strings)),
        };
        let address = self.sink + register;
        arbiter.update(self.slave, address, (bits.0, 0), keep_waiting)?;
        arbiter.update(self.slave, address, bits, keep_waiting)
    }

    /// Switches the strings and the boost module on at `brightness` (clamped to
    /// [`Self::maximum`]).
    pub fn light<R: RegisterIo>(
        &self,
        arbiter: &PmicArbiter<R>,
        brightness: u16,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), SpmiError> {
        let sinks = self.wired().fold(0u8, |sinks, string| {
            sinks | (1 << (CURRENT_SINK_SHIFT + string as u8))
        });
        for string in self.wired() {
            let block = self.sink + string * STRING_STRIDE;
            match self.generation {
                5 => {
                    let source = self.sink + WLED5_STRING_SOURCE + string * STRING_STRIDE;
                    arbiter.write(self.slave, source, &[0], keep_waiting)?;
                }
                _ => {
                    let enable = block + WLED4_STRING_ENABLE;
                    arbiter.update(self.slave, enable, (ENABLED, ENABLED), keep_waiting)?;
                }
            }
        }
        if self.generation == 5 {
            for (register, value) in [
                (WLED5_MODULE_A_SOURCE, 0),
                (WLED5_MODULE_A_WIDTH, WIDTH_15_BITS),
                (WLED5_MODULE_A_ENABLE, ENABLED),
            ] {
                arbiter.write(self.slave, self.sink + register, &[value], keep_waiting)?;
            }
        }
        let sink = self.sink + CURRENT_SINK;
        arbiter.update(self.slave, sink, (0xf0, sinks), keep_waiting)?;
        self.set_brightness(arbiter, brightness, keep_waiting)?;
        let module = self.control + MODULE_ENABLE;
        arbiter.update(self.slave, module, (ENABLED, ENABLED), keep_waiting)
    }

    /// Sets the brightness (clamped to [`Self::maximum`]) and latches it.
    pub fn set_brightness<R: RegisterIo>(
        &self,
        arbiter: &PmicArbiter<R>,
        brightness: u16,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), SpmiError> {
        let value = brightness.min(self.maximum()).to_le_bytes();
        match self.generation {
            5 => {
                let address = self.sink + WLED5_MODULE_A_BRIGHTNESS;
                arbiter.write(self.slave, address, &value, keep_waiting)?;
            }
            _ => {
                for string in self.wired() {
                    let address = self.sink + WLED4_STRING_BRIGHTNESS + string * STRING_STRIDE;
                    arbiter.write(self.slave, address, &value, keep_waiting)?;
                }
            }
        }
        self.sync(arbiter, keep_waiting)
    }
}
