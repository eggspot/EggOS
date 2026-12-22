//! Requests to the RPM over SMD (#234), how older Snapdragons (the MSM8916, MSM8974 and
//! MSM8996) switch their PMICs' regulators: a `req` header, the request (its number, the
//! active or sleep set, the resource type and number, the data's length), then key-value pairs
//! of a key, a length of 4 and a value. The RPM answers with a `req` header around messages,
//! `msg#` with the request's number and `err` with why it failed. A regulator is the resource
//! type `smpa`, `ldoa`, `vsa` and so on (the letter is the PMIC's) and its number, switched on
//! with `swen` and set with `uv`; the chip's core rail is voted on by corner, with `corn` (#238).

use super::glink::Doorbell;
use super::smd::{SmdChannel, SmdError};
use crate::io::RegisterIo;
use alloc::vec::Vec;

/// The name of the RPM's request channel.
pub const CHANNEL: &[u8] = b"rpm_requests";

const SERVICE_REQUEST: u32 = 0x0071_6572;
const MESSAGE_NUMBER: u32 = 0x2367_736d;
const MESSAGE_ERROR: u32 = 0x0072_7265;
const ACTIVE_SET: u32 = 0;
const KEY_SWITCH_ENABLE: u32 = 0x6e65_7773;
const KEY_MICROVOLTS: u32 = 0x0000_7675;
const KEY_CORNER: u32 = 0x6e72_6f63;
const VALUE_BYTES: u32 = 4;
const SWITCHING: [u8; 3] = *b"smp";
const LINEAR: [u8; 3] = *b"ldo";
const LOW_VOLTAGE_SWITCH: &[u8] = b"lvs";
const SECOND_PMICS: [&[u8]; 3] = [b"pmi8994", b"pmi8996", b"pmi8950"];

/// Why a request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpmError {
    Channel(SmdError),
    /// The RPM refused the request.
    Refused,
    /// The RPM did not answer before the deadline.
    TimedOut,
}

impl From<SmdError> for RpmError {
    fn from(error: SmdError) -> Self {
        Self::Channel(error)
    }
}

/// A regulator as the RPM names it: its resource type and number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpmRegulator {
    pub kind: u32,
    pub number: u32,
}

/// The MSM8996's core rail, which its audio DSP needs up.
pub const MSM8996_CORE_RAIL: RpmRegulator = RpmRegulator {
    kind: 0x6170_6d73,
    number: 1,
};
/// The highest corner the MSM8996's core rail is voted to.
pub const MSM8996_HIGHEST_CORNER: u32 = 6;

fn resource_type(prefix: [u8; 3], pmic: u8) -> u32 {
    u32::from_le_bytes([prefix[0], prefix[1], prefix[2], pmic])
}

/// The regulator a device tree node named `name` (`s3`, `l17`, `lvs1`) stands for, under a
/// regulators node whose `compatible` is `compatible` (`qcom,rpm-pm8916-regulators`).
pub fn regulator(name: &[u8], compatible: &[u8]) -> Option<RpmRegulator> {
    let second = SECOND_PMICS
        .iter()
        .any(|pmic| compatible.windows(pmic.len()).any(|part| part == *pmic));
    let pmic = if second { b'b' } else { b'a' };
    let name = name.split(|&byte| byte == b'@').next()?;
    let number = |digits: &[u8]| -> Option<u32> {
        let text = core::str::from_utf8(digits).ok()?;
        text.parse().ok().filter(|&number| number > 0)
    };
    if let Some(digits) = name.strip_prefix(LOW_VOLTAGE_SWITCH) {
        return Some(RpmRegulator {
            kind: u32::from_le_bytes(*b"vsa\0"),
            number: number(digits)?,
        });
    }
    let (&letter, digits) = name.split_first()?;
    let kind = match letter {
        b's' => resource_type(SWITCHING, pmic),
        b'l' => resource_type(LINEAR, pmic),
        _ => return None,
    };
    Some(RpmRegulator {
        kind,
        number: number(digits)?,
    })
}

/// The packet that asks for `pairs` (key, value) on resource `kind` number `number` in the
/// active set, numbered `message`.
pub fn request(message: u32, kind: u32, number: u32, pairs: &[(u32, u32)]) -> Vec<u8> {
    let data_bytes = pairs.len() as u32 * 12;
    let words = [
        SERVICE_REQUEST,
        20 + data_bytes,
        message,
        ACTIVE_SET,
        kind,
        number,
        data_bytes,
    ];
    let mut packet = Vec::with_capacity(28 + data_bytes as usize);
    for word in words {
        packet.extend_from_slice(&word.to_le_bytes());
    }
    for &(key, value) in pairs {
        for word in [key, VALUE_BYTES, value] {
            packet.extend_from_slice(&word.to_le_bytes());
        }
    }
    packet
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// Whether the RPM's answer `reply` accepted the request: a `req` answer without an `err`.
pub fn accepted(reply: &[u8]) -> Result<(), RpmError> {
    if word(reply, 0) != Some(SERVICE_REQUEST) {
        return Err(RpmError::Refused);
    }
    match messages(reply).any(|(kind, _)| kind == MESSAGE_ERROR) {
        true => Err(RpmError::Refused),
        false => Ok(()),
    }
}

fn messages(reply: &[u8]) -> impl Iterator<Item = (u32, usize)> {
    let end = word(reply, 4)
        .map_or(0, |bytes| (bytes as usize).saturating_add(8))
        .min(reply.len());
    let mut at = 8;
    core::iter::from_fn(move || {
        if at + 8 > end {
            return None;
        }
        let kind = word(reply, at)?;
        let length = word(reply, at + 4)? as usize;
        let data = at + 8;
        at = data.saturating_add(length).min(end).next_multiple_of(4);
        Some((kind, data))
    })
}

/// The number of the request that `reply` answers, when it names one.
pub fn answered_request(reply: &[u8]) -> Option<u32> {
    messages(reply)
        .find(|&(kind, _)| kind == MESSAGE_NUMBER)
        .and_then(|(_, data)| word(reply, data))
}

/// The RPM's request channel.
pub struct SmdRpm<R: RegisterIo, D: Doorbell> {
    pub channel: SmdChannel<R, D>,
    next_message: u32,
}

impl<R: RegisterIo, D: Doorbell> SmdRpm<R, D> {
    pub fn new(channel: SmdChannel<R, D>) -> Self {
        Self {
            channel,
            next_message: 1,
        }
    }

    /// Sends `pairs` for resource `kind` number `number` and waits for the RPM's answer.
    pub fn write(
        &mut self,
        kind: u32,
        number: u32,
        pairs: &[(u32, u32)],
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), RpmError> {
        let message = self.next_message;
        self.next_message = self.next_message.wrapping_add(1).max(1);
        self.channel.send(&request(message, kind, number, pairs))?;
        loop {
            if let Some(reply) = self.channel.receive() {
                if answered_request(&reply).is_none_or(|number| number == message) {
                    return accepted(&reply);
                }
                continue;
            }
            if !keep_waiting() {
                return Err(RpmError::TimedOut);
            }
            core::hint::spin_loop();
        }
    }

    /// Votes `rail` to `corner`.
    pub fn vote_corner(
        &mut self,
        rail: RpmRegulator,
        corner: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), RpmError> {
        self.write(
            rail.kind,
            rail.number,
            &[(KEY_CORNER, corner)],
            keep_waiting,
        )
    }

    /// Switches `regulator` on at `microvolts` (left as it is when 0).
    pub fn enable_regulator(
        &mut self,
        regulator: RpmRegulator,
        microvolts: u32,
        keep_waiting: &mut dyn FnMut() -> bool,
    ) -> Result<(), RpmError> {
        let mut pairs = Vec::with_capacity(2);
        pairs.push((KEY_SWITCH_ENABLE, 1));
        if microvolts != 0 {
            pairs.push((KEY_MICROVOLTS, microvolts));
        }
        self.write(regulator.kind, regulator.number, &pairs, keep_waiting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regulator_names_become_rpm_resources() {
        let pm8916 = b"qcom,rpm-pm8916-regulators";
        assert_eq!(
            regulator(b"l17", pm8916),
            Some(RpmRegulator {
                kind: 0x616f_646c,
                number: 17
            })
        );
        assert_eq!(regulator(b"s3", pm8916).unwrap().kind, 0x6170_6d73);
        assert_eq!(
            regulator(b"s1", b"qcom,rpm-pmi8994-regulators")
                .unwrap()
                .kind,
            0x6270_6d73
        );
        assert_eq!(regulator(b"lvs2", pm8916).unwrap().kind, 0x0061_7376);
        assert_eq!(regulator(b"bob", pm8916), None);
        assert_eq!(regulator(b"s1", pm8916), Some(MSM8996_CORE_RAIL));
        assert_eq!(KEY_CORNER.to_le_bytes(), *b"corn");
    }

    #[test]
    fn a_request_carries_its_pairs_and_an_error_answer_is_a_refusal() {
        let packet = request(7, 0x616f_646c, 17, &[(KEY_SWITCH_ENABLE, 1)]);
        assert_eq!(packet.len(), 40);
        assert_eq!(word(&packet, 4), Some(32));
        assert_eq!(word(&packet, 8), Some(7));
        assert_eq!(word(&packet, 28), Some(KEY_SWITCH_ENABLE));
        let mut ok = Vec::new();
        for value in [SERVICE_REQUEST, 12, MESSAGE_NUMBER, 4, 7] {
            ok.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(accepted(&ok), Ok(()));
        assert_eq!(answered_request(&ok), Some(7));
        let mut refused = ok.clone();
        refused[4..8].copy_from_slice(&40u32.to_le_bytes());
        for value in [MESSAGE_ERROR, 24] {
            refused.extend_from_slice(&value.to_le_bytes());
        }
        refused.extend_from_slice(b"resource does not exist\0");
        assert_eq!(accepted(&refused), Err(RpmError::Refused));
    }
}
