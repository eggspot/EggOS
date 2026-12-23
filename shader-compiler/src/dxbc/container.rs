//! The file a compiled Direct3D shader comes in: named parts, one of them the program, others
//! what goes in and out of it.

use super::Error;
use alloc::string::String;
use alloc::vec::Vec;

const MAGIC: u32 = u32::from_le_bytes(*b"DXBC");
const HEADER_BYTES: usize = 32;
const MOST_PARTS: usize = 64;
const MOST_ELEMENTS: usize = 256;

/// The 32-bit word at byte `at`.
pub(crate) fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// The whole words of `bytes`.
pub(crate) fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

/// The text at byte `at`, up to its zero.
pub(crate) fn text(bytes: &[u8], at: usize) -> Option<String> {
    let rest = bytes.get(at..)?;
    let end = rest.iter().position(|&byte| byte == 0)?;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// The parts of a compiled shader.
#[derive(Debug, Clone)]
pub struct Container<'a> {
    parts: Vec<([u8; 4], &'a [u8])>,
}

impl<'a> Container<'a> {
    /// The parts of the file in `bytes`.
    ///
    /// # Errors
    /// When it is no such file or a part reaches past its end.
    pub fn read(bytes: &'a [u8]) -> Result<Self, Error> {
        if bytes.len() < HEADER_BYTES || word(bytes, 0) != Some(MAGIC) {
            return Err(Error::Malformed);
        }
        let count = word(bytes, HEADER_BYTES - 4).ok_or(Error::Malformed)? as usize;
        if count > MOST_PARTS {
            return Err(Error::TooLarge);
        }
        let parts = (0..count)
            .map(|part| {
                let at = word(bytes, HEADER_BYTES + 4 * part)? as usize;
                let name = word(bytes, at)?.to_le_bytes();
                let size = word(bytes, at.checked_add(4)?)? as usize;
                let first = at.checked_add(8)?;
                Some((name, bytes.get(first..first.checked_add(size)?)?))
            })
            .collect::<Option<_>>()
            .ok_or(Error::Malformed)?;
        Ok(Self { parts })
    }

    /// The bytes of the part called `name`.
    pub fn part(&self, name: &[u8; 4]) -> Option<&'a [u8]> {
        self.parts
            .iter()
            .find(|(found, _)| found == name)
            .map(|&(_, bytes)| bytes)
    }

    /// What goes into the shader.
    ///
    /// # Errors
    /// When the part is damaged.
    pub fn inputs(&self) -> Result<Vec<Element>, Error> {
        self.signature(&[*b"ISG1", *b"ISGN"])
    }

    /// What comes out of the shader.
    ///
    /// # Errors
    /// When the part is damaged.
    pub fn outputs(&self) -> Result<Vec<Element>, Error> {
        self.signature(&[*b"OSG1", *b"OSG5", *b"OSGN"])
    }

    /// What a whole patch has.
    ///
    /// # Errors
    /// When the part is damaged.
    pub fn patch(&self) -> Result<Vec<Element>, Error> {
        self.signature(&[*b"PSG1", *b"PCSG"])
    }

    fn signature(&self, names: &[[u8; 4]]) -> Result<Vec<Element>, Error> {
        for name in names {
            if let Some(bytes) = self.part(name) {
                return read_signature(name, bytes).ok_or(Error::Malformed);
            }
        }
        Ok(Vec::new())
    }
}

/// What the bits of a component are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComponentKind {
    Unsigned,
    Signed,
    #[default]
    Float,
}

/// One entry of a signature: a semantic and the register it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// The semantic's name, such as `TEXCOORD`, and its number.
    pub name: String,
    pub index: u32,
    /// What it means to the pipeline, as `D3D_NAME` numbers it; 0 for nothing.
    pub system: u32,
    pub kind: ComponentKind,
    /// The register, or all ones for one that isn't in the register file, such as a depth.
    pub register: u32,
    /// The components it has, a bit each.
    pub mask: u8,
    /// The components an input's shader always reads, or an output's never writes.
    pub used: u8,
    pub stream: u32,
}

fn read_signature(name: &[u8; 4], bytes: &[u8]) -> Option<Vec<Element>> {
    let (size, first) = match name[3] {
        b'1' => (32, 4),
        b'5' => (28, 4),
        _ => (24, 0),
    };
    let count = word(bytes, 0)? as usize;
    let table = word(bytes, 4)? as usize;
    if count > MOST_ELEMENTS {
        return None;
    }
    (0..count)
        .map(|entry| {
            let at = table.checked_add(entry * size)?;
            let field = |index: usize| word(bytes, at.checked_add(first + 4 * index)?);
            let masks = field(5)?;
            Some(Element {
                name: text(bytes, field(0)? as usize)?,
                index: field(1)?,
                system: field(2)?,
                kind: match field(3)? {
                    1 | 4 | 7 => ComponentKind::Unsigned,
                    2 | 5 | 8 => ComponentKind::Signed,
                    _ => ComponentKind::Float,
                },
                register: field(4)?,
                mask: masks as u8 & 0xf,
                used: (masks >> 8) as u8 & 0xf,
                stream: match first {
                    0 => 0,
                    _ => word(bytes, at)?,
                },
            })
        })
        .collect()
}
