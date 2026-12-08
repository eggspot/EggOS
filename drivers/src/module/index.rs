//! The module index the build writes into the kernel (#192), like Linux's `modules.alias`:
//! for each module its name, the SHA-256 of its object, the bytes its layout takes (and of
//! them the executed run's, [`super::image::Plan`]), and the
//! devices its drivers take (PCI ids, id ranges and classes, ACPI `_HID`s, device-tree
//! `compatible` strings, virtio types). The kernel loads a module when a device no built-in
//! driver took matches it, and refuses an object whose hash is not the index's.
//!
//! The format: `EGMI`, a version (u16) and the module count (u16); each module then its name
//! (a length byte and the bytes), its 32-byte hash, its layout's and executed run's bytes (two
//! u32s), its match count
//! (u16) and its matches, each a kind byte and its fields, little-endian.

use alloc::vec::Vec;

const MAGIC: &[u8; 4] = b"EGMI";
const FORMAT_VERSION: u16 = 1;
/// The bytes of a module's hash.
pub const HASH_BYTES: usize = 32;

const KIND_PCI_ID: u8 = 1;
const KIND_PCI_RANGE: u8 = 2;
const KIND_PCI_CLASS: u8 = 3;
const KIND_ACPI: u8 = 4;
const KIND_COMPATIBLE: u8 = 5;
const KIND_VIRTIO: u8 = 6;
const KIND_PCI_VENDOR_CLASS: u8 = 7;

/// A device a module's drivers take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleMatch<'a> {
    PciId { vendor: u16, device: u16 },
    PciIdRange { vendor: u16, first: u16, last: u16 },
    PciClass { class: u8, subclass: u8 },
    PciVendorClass { vendor: u16, class: u8, subclass: u8 },
    AcpiHid(&'a [u8]),
    Compatible(&'a [u8]),
    VirtioId(u32),
}

/// One module of the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModuleEntry<'a> {
    pub name: &'a str,
    pub hash: &'a [u8; HASH_BYTES],
    pub layout_bytes: u32,
    pub executed_bytes: u32,
    match_count: u16,
    matches: &'a [u8],
}

/// A parsed index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModuleIndex<'a> {
    count: u16,
    entries: &'a [u8],
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let taken = self.bytes.get(self.at..self.at.checked_add(count)?)?;
        self.at += count;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn half(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    fn word(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn short_text(&mut self) -> Option<&'a [u8]> {
        let length = usize::from(self.byte()?);
        self.take(length)
    }

    fn one_match(&mut self) -> Option<ModuleMatch<'a>> {
        Some(match self.byte()? {
            KIND_PCI_ID => ModuleMatch::PciId {
                vendor: self.half()?,
                device: self.half()?,
            },
            KIND_PCI_RANGE => ModuleMatch::PciIdRange {
                vendor: self.half()?,
                first: self.half()?,
                last: self.half()?,
            },
            KIND_PCI_CLASS => ModuleMatch::PciClass {
                class: self.byte()?,
                subclass: self.byte()?,
            },
            KIND_PCI_VENDOR_CLASS => ModuleMatch::PciVendorClass {
                vendor: self.half()?,
                class: self.byte()?,
                subclass: self.byte()?,
            },
            KIND_ACPI => ModuleMatch::AcpiHid(self.short_text()?),
            KIND_COMPATIBLE => ModuleMatch::Compatible(self.short_text()?),
            KIND_VIRTIO => ModuleMatch::VirtioId(self.word()?),
            _ => return None,
        })
    }

    fn entry(&mut self) -> Option<ModuleEntry<'a>> {
        let bytes = self.bytes;
        let name = core::str::from_utf8(self.short_text()?).ok()?;
        let hash = self.take(HASH_BYTES)?.try_into().ok()?;
        let layout_bytes = self.word()?;
        let executed_bytes = self.word()?;
        let match_count = self.half()?;
        let start = self.at;
        for _ in 0..match_count {
            self.one_match()?;
        }
        Some(ModuleEntry {
            name,
            hash,
            layout_bytes,
            executed_bytes,
            match_count,
            matches: bytes.get(start..self.at)?,
        })
    }
}

/// The index in `bytes`; an empty one for no bytes, `None` when damaged.
pub fn parse(bytes: &[u8]) -> Option<ModuleIndex<'_>> {
    if bytes.is_empty() {
        return Some(ModuleIndex {
            count: 0,
            entries: &[],
        });
    }
    let mut reader = Reader { bytes, at: 0 };
    if reader.take(4)? != MAGIC || reader.half()? != FORMAT_VERSION {
        return None;
    }
    let count = reader.half()?;
    let entries = &bytes[reader.at..];
    let index = ModuleIndex { count, entries };
    (index.entries().count() == usize::from(count)).then_some(index)
}

impl<'a> ModuleIndex<'a> {
    /// Its modules, in order.
    pub fn entries(&self) -> impl Iterator<Item = ModuleEntry<'a>> + use<'a> {
        let mut reader = Reader {
            bytes: self.entries,
            at: 0,
        };
        let mut left = self.count;
        core::iter::from_fn(move || {
            left = left.checked_sub(1)?;
            reader.entry()
        })
    }

    /// The module named `name`.
    pub fn find(&self, name: &str) -> Option<ModuleEntry<'a>> {
        self.entries().find(|entry| entry.name == name)
    }

    /// The module whose matches `rank` ranks best (lowest), and that rank.
    pub fn best(
        &self,
        rank: &mut dyn FnMut(&ModuleMatch<'a>) -> Option<u32>,
    ) -> Option<(ModuleEntry<'a>, u32)> {
        self.entries()
            .filter_map(|entry| {
                let best = entry.matches().filter_map(|one| rank(&one)).min()?;
                Some((entry, best))
            })
            .min_by_key(|&(_, best)| best)
    }

    /// Whether it lists no module.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl<'a> ModuleEntry<'a> {
    /// The devices its drivers take.
    pub fn matches(&self) -> impl Iterator<Item = ModuleMatch<'a>> + use<'a> {
        let mut reader = Reader {
            bytes: self.matches,
            at: 0,
        };
        let mut left = self.match_count;
        core::iter::from_fn(move || {
            left = left.checked_sub(1)?;
            reader.one_match()
        })
    }
}

/// A module as the build describes it, for [`encode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRecord<'a> {
    pub name: &'a str,
    pub hash: [u8; HASH_BYTES],
    pub layout_bytes: u32,
    pub executed_bytes: u32,
    pub matches: Vec<ModuleMatch<'a>>,
}

fn push_text(out: &mut Vec<u8>, text: &[u8]) {
    out.push(text.len().min(255) as u8);
    out.extend_from_slice(&text[..text.len().min(255)]);
}

/// The index listing `modules`.
pub fn encode(modules: &[ModuleRecord<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&(modules.len() as u16).to_le_bytes());
    for module in modules {
        push_text(&mut out, module.name.as_bytes());
        out.extend_from_slice(&module.hash);
        out.extend_from_slice(&module.layout_bytes.to_le_bytes());
        out.extend_from_slice(&module.executed_bytes.to_le_bytes());
        out.extend_from_slice(&(module.matches.len() as u16).to_le_bytes());
        for one in &module.matches {
            match *one {
                ModuleMatch::PciId { vendor, device } => {
                    out.push(KIND_PCI_ID);
                    out.extend_from_slice(&vendor.to_le_bytes());
                    out.extend_from_slice(&device.to_le_bytes());
                }
                ModuleMatch::PciIdRange {
                    vendor,
                    first,
                    last,
                } => {
                    out.push(KIND_PCI_RANGE);
                    for value in [vendor, first, last] {
                        out.extend_from_slice(&value.to_le_bytes());
                    }
                }
                ModuleMatch::PciClass { class, subclass } => {
                    out.extend_from_slice(&[KIND_PCI_CLASS, class, subclass]);
                }
                ModuleMatch::PciVendorClass {
                    vendor,
                    class,
                    subclass,
                } => {
                    out.push(KIND_PCI_VENDOR_CLASS);
                    out.extend_from_slice(&vendor.to_le_bytes());
                    out.extend_from_slice(&[class, subclass]);
                }
                ModuleMatch::AcpiHid(hid) => {
                    out.push(KIND_ACPI);
                    push_text(&mut out, hid);
                }
                ModuleMatch::Compatible(text) => {
                    out.push(KIND_COMPATIBLE);
                    push_text(&mut out, text);
                }
                ModuleMatch::VirtioId(id) => {
                    out.push(KIND_VIRTIO);
                    out.extend_from_slice(&id.to_le_bytes());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn sample() -> Vec<u8> {
        encode(&[
            ModuleRecord {
                name: "ethernet",
                hash: [1; HASH_BYTES],
                layout_bytes: 0x2_0000,
                executed_bytes: 0x1_8000,
                matches: vec![ModuleMatch::PciClass {
                    class: 2,
                    subclass: 0,
                }],
            },
            ModuleRecord {
                name: "nvidia-display",
                hash: [2; HASH_BYTES],
                layout_bytes: 0x6_0000,
                executed_bytes: 0x5_0000,
                matches: vec![
                    ModuleMatch::PciIdRange {
                        vendor: 0x10de,
                        first: 0,
                        last: 0xffff,
                    },
                    ModuleMatch::AcpiHid(b"NVDA0820"),
                ],
            },
        ])
    }

    #[test]
    fn the_index_round_trips_and_finds_the_best_module() {
        let bytes = sample();
        let index = parse(&bytes).unwrap();
        assert_eq!(index.entries().count(), 2);
        let nvidia = index.find("nvidia-display").unwrap();
        assert_eq!(nvidia.hash, &[2; HASH_BYTES]);
        assert_eq!(nvidia.matches().count(), 2);
        let (found, rank) = index
            .best(&mut |one| match one {
                ModuleMatch::PciIdRange { vendor: 0x10de, .. } => Some(1),
                ModuleMatch::PciClass { class: 3, .. } => Some(2),
                _ => None,
            })
            .unwrap();
        assert_eq!((found.name, rank), ("nvidia-display", 1));
    }

    #[test]
    fn an_empty_index_lists_nothing_and_a_damaged_one_is_refused() {
        assert!(parse(&[]).unwrap().is_empty());
        let mut bytes = sample();
        bytes.truncate(bytes.len() - 3);
        assert_eq!(parse(&bytes), None);
        bytes[0] = b'X';
        assert_eq!(parse(&bytes), None);
    }
}
