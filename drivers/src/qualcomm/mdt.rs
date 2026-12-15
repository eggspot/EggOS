//! Qualcomm's split firmware images (#230): a 32-bit ELF whose first program header covers the
//! ELF and program headers, one segment holding the signed hash table, and loadable segments
//! that sit either in the same file (`.mbn`) or in files of their own named after the segment
//! (`adsp.mdt` with `adsp.b02`, `adsp.b03`, ...). TrustZone gets the headers and the hash as
//! metadata, then checks the segments once they are copied into the coprocessor's memory.

use alloc::vec::Vec;

const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
const ELF_HEADER_BYTES: usize = 52;
const PROGRAM_HEADER_BYTES: usize = 32;
const SECTION_HEADER_BYTES: usize = 40;
const PT_LOAD: u32 = 1;
const SEGMENT_KIND_MASK: u32 = 7 << 24;
const HASH_SEGMENT: u32 = 2 << 24;
const RELOCATABLE: u32 = 1 << 27;
const PAGE: u64 = 4096;

/// One program header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub kind: u32,
    pub offset: u32,
    pub physical: u32,
    pub file_bytes: u32,
    pub memory_bytes: u32,
    pub flags: u32,
}

impl Segment {
    fn is_hash(&self) -> bool {
        self.flags & SEGMENT_KIND_MASK == HASH_SEGMENT
    }

    /// Whether the segment is copied into the coprocessor's memory.
    pub fn is_loadable(&self) -> bool {
        self.kind == PT_LOAD && !self.is_hash() && self.memory_bytes != 0
    }
}

/// Why an image could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MdtError {
    /// The headers are not those of a 32-bit ELF image of this kind.
    NotAnImage,
    /// No segment holds the hash table.
    NoHash,
    /// A segment's file (`.bNN`) is missing or shorter than its header says.
    MissingSegment(usize),
    /// A segment falls outside the memory set aside for the coprocessor.
    OutsideMemory(usize),
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn half(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// The program headers of `image`, the file named in the device tree.
pub fn segments(image: &[u8]) -> Result<Vec<Segment>, MdtError> {
    let header = image.get(..ELF_HEADER_BYTES).ok_or(MdtError::NotAnImage)?;
    if header[..4] != ELF_MAGIC || half(header, 42) != Some(PROGRAM_HEADER_BYTES as u16) {
        return Err(MdtError::NotAnImage);
    }
    let table = word(header, 28).ok_or(MdtError::NotAnImage)? as usize;
    let count = half(header, 44).ok_or(MdtError::NotAnImage)? as usize;
    let sections = half(header, 48).ok_or(MdtError::NotAnImage)? as usize;
    let section_size = half(header, 46).ok_or(MdtError::NotAnImage)? as usize;
    if sections != 0 && section_size != SECTION_HEADER_BYTES {
        return Err(MdtError::NotAnImage);
    }
    (0..count)
        .map(|index| {
            let at = table + index * PROGRAM_HEADER_BYTES;
            let entry = image
                .get(at..at + PROGRAM_HEADER_BYTES)
                .ok_or(MdtError::NotAnImage)?;
            let field = |offset| word(entry, offset).ok_or(MdtError::NotAnImage);
            Ok(Segment {
                kind: field(0)?,
                offset: field(4)?,
                physical: field(12)?,
                file_bytes: field(16)?,
                memory_bytes: field(20)?,
                flags: field(24)?,
            })
        })
        .collect()
}

/// The name of the file that holds segment `index` of the image named `name`: its last three
/// characters become `bNN`.
pub fn segment_file_name(name: &str, index: usize) -> Option<alloc::string::String> {
    let stem = name.get(..name.len().checked_sub(3)?)?;
    Some(alloc::format!("{stem}b{index:02}"))
}

/// The metadata TrustZone checks: the bytes the first program header covers (the ELF and
/// program headers), then the hash segment, from `image` or from its own file through
/// `segment_file`.
pub fn metadata(
    image: &[u8],
    segment_file: &mut dyn FnMut(usize) -> Option<Vec<u8>>,
) -> Result<Vec<u8>, MdtError> {
    let all = segments(image)?;
    if all.len() < 2 || all[0].kind == PT_LOAD {
        return Err(MdtError::NotAnImage);
    }
    let hash_index = all
        .iter()
        .skip(1)
        .position(Segment::is_hash)
        .map(|position| position + 1)
        .ok_or(MdtError::NoHash)?;
    let headers = all[0].file_bytes as usize;
    let hash = all[hash_index];
    let hash_bytes = hash.file_bytes as usize;
    let mut out = Vec::with_capacity(headers + hash_bytes);
    out.extend_from_slice(image.get(..headers).ok_or(MdtError::NotAnImage)?);
    let packed = headers + hash_bytes == image.len();
    let inside = hash.offset as usize + hash_bytes <= image.len();
    if packed {
        out.extend_from_slice(&image[headers..]);
    } else if inside {
        out.extend_from_slice(&image[hash.offset as usize..hash.offset as usize + hash_bytes]);
    } else {
        let file = segment_file(hash_index).ok_or(MdtError::MissingSegment(hash_index))?;
        out.extend_from_slice(
            file.get(..hash_bytes)
                .ok_or(MdtError::MissingSegment(hash_index))?,
        );
    }
    Ok(out)
}

/// Where the loadable segments sit: the lowest physical address, the end of the highest
/// rounded up to a page, and whether the image may be placed anywhere (relocatable).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub lowest: u64,
    pub end: u64,
    pub relocatable: bool,
}

impl Layout {
    /// The bytes the image spans.
    pub fn span(&self) -> u64 {
        self.end.saturating_sub(self.lowest)
    }
}

/// The layout of `image`'s loadable segments.
pub fn layout(image: &[u8]) -> Result<Layout, MdtError> {
    let mut layout = Layout {
        lowest: u64::MAX,
        end: 0,
        relocatable: false,
    };
    for segment in segments(image)?
        .iter()
        .filter(|segment| segment.is_loadable())
    {
        layout.relocatable |= segment.flags & RELOCATABLE != 0;
        let start = u64::from(segment.physical);
        layout.lowest = layout.lowest.min(start);
        let end = (start + u64::from(segment.memory_bytes)).next_multiple_of(PAGE);
        layout.end = layout.end.max(end);
    }
    match layout.end {
        0 => Err(MdtError::NotAnImage),
        _ => Ok(layout),
    }
}

/// Copies `image`'s loadable segments into `memory`, the coprocessor's memory at physical
/// address `memory_start`, zeroing what each segment's file part leaves, and returns the
/// address the segments were placed relative to.
pub fn load(
    image: &[u8],
    memory: &mut [u8],
    memory_start: u64,
    segment_file: &mut dyn FnMut(usize) -> Option<Vec<u8>>,
) -> Result<u64, MdtError> {
    let all = segments(image)?;
    let found = layout(image)?;
    let base = match found.relocatable {
        true => found.lowest,
        false => memory_start,
    };
    let split = all.iter().any(|segment| {
        segment.file_bytes != 0
            && segment.offset as usize + segment.file_bytes as usize > image.len()
    });
    for (index, segment) in all.iter().enumerate() {
        if !segment.is_loadable() {
            continue;
        }
        let start = u64::from(segment.physical)
            .checked_sub(base)
            .ok_or(MdtError::OutsideMemory(index))? as usize;
        let length = segment.memory_bytes as usize;
        let file_bytes = segment.file_bytes as usize;
        if file_bytes > length {
            return Err(MdtError::NotAnImage);
        }
        let end = start
            .checked_add(length)
            .ok_or(MdtError::OutsideMemory(index))?;
        let target = memory
            .get_mut(start..end)
            .ok_or(MdtError::OutsideMemory(index))?;
        if file_bytes != 0 {
            let source = match split {
                false => image
                    .get(segment.offset as usize..segment.offset as usize + file_bytes)
                    .ok_or(MdtError::MissingSegment(index))?
                    .to_vec(),
                true => segment_file(index).ok_or(MdtError::MissingSegment(index))?,
            };
            target[..file_bytes].copy_from_slice(
                source
                    .get(..file_bytes)
                    .ok_or(MdtError::MissingSegment(index))?,
            );
        }
        target[file_bytes..].fill(0);
    }
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn image(split: bool) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x200];
        bytes[..4].copy_from_slice(&ELF_MAGIC);
        bytes[28..32].copy_from_slice(&52u32.to_le_bytes());
        bytes[42..44].copy_from_slice(&32u16.to_le_bytes());
        bytes[44..46].copy_from_slice(&3u16.to_le_bytes());
        let headers: [[u32; 8]; 3] = [
            [0, 0, 0, 0, 0x94, 0, 0, 0],
            [0, 0x100, 0, 0, 0x40, 0x1000, HASH_SEGMENT, 0],
            [
                PT_LOAD,
                0x180,
                0x8600_0000,
                0x8600_0000,
                0x20,
                0x100,
                RELOCATABLE,
                0,
            ],
        ];
        for (index, header) in headers.iter().enumerate() {
            for (field, value) in header.iter().enumerate() {
                let at = 52 + index * 32 + field * 4;
                bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        bytes[0x100..0x140].fill(0xaa);
        bytes[0x180..0x1a0].fill(0x55);
        if split {
            bytes.truncate(0x140);
        }
        bytes
    }

    #[test]
    fn the_metadata_is_the_headers_then_the_hash() {
        let image = image(false);
        let metadata = metadata(&image, &mut |_| None).unwrap();
        assert_eq!(metadata.len(), 0x94 + 0x40);
        assert_eq!(metadata[0x94..], [0xaa; 0x40]);
        assert_eq!(
            layout(&image),
            Ok(Layout {
                lowest: 0x8600_0000,
                end: 0x8600_1000,
                relocatable: true,
            })
        );
    }

    #[test]
    fn a_relocatable_image_loads_from_its_lowest_address_and_split_segments_come_from_files() {
        let image = image(true);
        let mut memory = vec![0xffu8; 0x1000];
        let mut asked = Vec::new();
        let base = load(&image, &mut memory, 0x9000_0000, &mut |index| {
            asked.push(index);
            Some(vec![0x33; 0x20])
        })
        .unwrap();
        assert_eq!(base, 0x8600_0000);
        assert_eq!(asked, [2]);
        assert_eq!(memory[..0x20], [0x33; 0x20]);
        assert_eq!(memory[0x20..0x100], [0; 0xe0]);
        assert_eq!(memory[0x100], 0xff);
        assert_eq!(
            segment_file_name("qcom/adsp.mdt", 2).unwrap(),
            "qcom/adsp.b02"
        );
    }
}
