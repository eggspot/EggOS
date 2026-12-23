//! The layer under the module: a stream of bits with blocks in blocks, and records whose
//! shortened forms the stream itself defines.

use super::Malformed;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;

const MAGIC: u64 = 0xdec0_4342;
/// The magic of a header that says where the bitcode is.
const WRAPPER_MAGIC: u64 = 0x0b17_c0de;
const BLOCK_INFO: u32 = 0;
const MOST_DEPTH: u32 = 16;
/// The most numbers all records together hold.
const MOST_NUMBERS: usize = 1 << 26;

#[derive(Debug, Clone, Default)]
pub(super) struct Record<'a> {
    pub code: u32,
    pub values: Vec<u64>,
    pub blob: &'a [u8],
}

#[derive(Debug, Clone)]
pub(super) enum Item<'a> {
    Block(Block<'a>),
    Record(Record<'a>),
}

#[derive(Debug, Clone)]
pub(super) struct Block<'a> {
    pub id: u32,
    pub items: Vec<Item<'a>>,
}

impl<'a> Block<'a> {
    pub fn records(&self) -> impl Iterator<Item = &Record<'a>> {
        self.items.iter().filter_map(|item| match item {
            Item::Record(record) => Some(record),
            Item::Block(_) => None,
        })
    }

    pub fn blocks(&self, id: u32) -> impl Iterator<Item = &Block<'a>> {
        self.items.iter().filter_map(move |item| match item {
            Item::Block(block) if block.id == id => Some(block),
            _ => None,
        })
    }
}

/// One field of a shortened record.
#[derive(Debug, Clone, Copy)]
enum Field {
    Literal(u64),
    Fixed(u32),
    Variable(u32),
    Character,
    Array,
    Blob,
}

type Form = Rc<[Field]>;

struct Reader<'a> {
    bytes: &'a [u8],
    /// The next bit.
    at: usize,
    /// The forms the stream defines for every block of a number.
    forms: BTreeMap<u32, Vec<Form>>,
    /// How many numbers may still be read.
    left: usize,
}

/// The blocks of the bitcode in `bytes`.
pub(super) fn read(bytes: &[u8]) -> Result<Vec<Block<'_>>, Malformed> {
    let mut reader = Reader {
        bytes,
        at: 0,
        forms: BTreeMap::new(),
        left: MOST_NUMBERS,
    };
    let mut magic = reader.fixed(32)?;
    if magic == WRAPPER_MAGIC {
        reader.fixed(32)?;
        let first = reader.fixed(32)? as usize;
        let size = reader.fixed(32)? as usize;
        let end = first.checked_add(size).ok_or(Malformed)?;
        reader.bytes = bytes.get(first..end).ok_or(Malformed)?;
        reader.at = 0;
        magic = reader.fixed(32)?;
    }
    if magic != MAGIC {
        return Err(Malformed);
    }
    let mut blocks = Vec::new();
    while reader.at + 32 <= 8 * reader.bytes.len() {
        if reader.fixed(2)? != 1 {
            break;
        }
        blocks.push(reader.block(0)?);
    }
    Ok(blocks)
}

impl<'a> Reader<'a> {
    fn fixed(&mut self, bits: u32) -> Result<u64, Malformed> {
        if bits > 64 {
            return Err(Malformed);
        }
        let end = self.at + bits as usize;
        let bytes = self
            .bytes
            .get(self.at / 8..end.div_ceil(8))
            .ok_or(Malformed)?;
        let mut whole = 0u128;
        for (place, &byte) in bytes.iter().enumerate() {
            whole |= u128::from(byte) << (8 * place);
        }
        let value = whole >> (self.at % 8) & ((1u128 << bits) - 1);
        self.at = end;
        Ok(value as u64)
    }

    fn variable(&mut self, bits: u32) -> Result<u64, Malformed> {
        if !(2..=32).contains(&bits) {
            return Err(Malformed);
        }
        let goes_on = 1u64 << (bits - 1);
        let mut value = 0;
        let mut shift = 0;
        loop {
            let part = self.fixed(bits)?;
            if shift >= 64 {
                return Err(Malformed);
            }
            value |= (part & (goes_on - 1)) << shift;
            if part & goes_on == 0 {
                return Ok(value);
            }
            shift += bits - 1;
        }
    }

    fn align(&mut self) {
        self.at = self.at.next_multiple_of(32);
    }

    fn number(&mut self, field: Field) -> Result<u64, Malformed> {
        self.left = self.left.checked_sub(1).ok_or(Malformed)?;
        match field {
            Field::Literal(value) => Ok(value),
            Field::Fixed(bits) => self.fixed(bits),
            Field::Variable(bits) => self.variable(bits),
            Field::Character => {
                const CHARACTERS: &[u8; 64] =
                    b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._";
                Ok(CHARACTERS[self.fixed(6)? as usize].into())
            }
            Field::Array | Field::Blob => Err(Malformed),
        }
    }

    /// The block whose start marker was just read.
    fn block(&mut self, depth: u32) -> Result<Block<'a>, Malformed> {
        if depth >= MOST_DEPTH {
            return Err(Malformed);
        }
        let id = self.variable(8)? as u32;
        let width = self.variable(4)? as u32;
        if !(2..=32).contains(&width) {
            return Err(Malformed);
        }
        self.align();
        self.fixed(32)?;
        let mut forms = self.forms.get(&id).cloned().unwrap_or_default();
        let mut items = Vec::new();
        let mut described = None;
        loop {
            match self.fixed(width)? {
                0 => {
                    self.align();
                    return Ok(Block { id, items });
                }
                1 => items.push(Item::Block(self.block(depth + 1)?)),
                2 => {
                    let form = self.form()?;
                    match described.filter(|_| id == BLOCK_INFO) {
                        Some(of) => self.forms.entry(of).or_default().push(form),
                        None => forms.push(form),
                    }
                }
                3 => {
                    let code = self.variable(6)? as u32;
                    let count = self.variable(6)?;
                    let mut values = Vec::new();
                    for _ in 0..count {
                        values.push(self.number(Field::Variable(6))?);
                    }
                    if id == BLOCK_INFO && code == 1 {
                        described = values.first().map(|&of| of as u32);
                    }
                    items.push(Item::Record(Record {
                        code,
                        values,
                        blob: &[],
                    }));
                }
                form => {
                    let form = forms.get(form as usize - 4).cloned().ok_or(Malformed)?;
                    items.push(Item::Record(self.shortened(&form)?));
                }
            }
        }
    }

    fn form(&mut self) -> Result<Form, Malformed> {
        let count = self.variable(5)?;
        let mut fields = Vec::new();
        for _ in 0..count {
            let is_literal = self.fixed(1)? != 0;
            fields.push(match is_literal {
                true => Field::Literal(self.variable(8)?),
                false => match self.fixed(3)? {
                    encoding @ (1 | 2) => match (encoding, self.variable(5)? as u32) {
                        (_, 0) => Field::Literal(0),
                        (1, bits) => Field::Fixed(bits),
                        (_, bits) => Field::Variable(bits),
                    },
                    3 => Field::Array,
                    4 => Field::Character,
                    5 => Field::Blob,
                    _ => return Err(Malformed),
                },
            });
        }
        Ok(fields.into())
    }

    fn shortened(&mut self, form: &[Field]) -> Result<Record<'a>, Malformed> {
        let mut values = Vec::new();
        let mut blob: &'a [u8] = &[];
        let mut fields = form.iter();
        while let Some(&field) = fields.next() {
            match field {
                Field::Array => {
                    let &element = fields.next().ok_or(Malformed)?;
                    for _ in 0..self.variable(6)? {
                        values.push(self.number(element)?);
                    }
                }
                Field::Blob => {
                    let size = self.variable(6)? as usize;
                    self.align();
                    let first = self.at / 8;
                    let end = first.checked_add(size).ok_or(Malformed)?;
                    blob = self.bytes.get(first..end).ok_or(Malformed)?;
                    self.at = 8 * end;
                    self.align();
                }
                field => values.push(self.number(field)?),
            }
        }
        if values.is_empty() {
            return Err(Malformed);
        }
        let code = values.remove(0) as u32;
        Ok(Record { code, values, blob })
    }
}
