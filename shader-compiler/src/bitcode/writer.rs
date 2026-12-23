//! Writes small modules for the tests of what reads them.

use alloc::vec::Vec;

#[derive(Debug, Default)]
pub(crate) struct Writer {
    pub bytes: Vec<u8>,
    bits: usize,
    /// Where the size of each open block goes, and the width of the block around it.
    open: Vec<(usize, u32)>,
    width: u32,
}

impl Writer {
    pub fn new() -> Self {
        let mut writer = Self {
            width: 2,
            ..Self::default()
        };
        writer.fixed(0xdec0_4342, 32);
        writer
    }

    pub fn fixed(&mut self, value: u64, bits: u32) {
        for place in 0..bits {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= ((value >> place & 1) as u8) << (self.bits % 8);
            self.bits += 1;
        }
    }

    pub fn variable(&mut self, mut value: u64, bits: u32) {
        let goes_on = 1 << (bits - 1);
        while value >= goes_on {
            self.fixed(value & (goes_on - 1) | goes_on, bits);
            value >>= bits - 1;
        }
        self.fixed(value, bits);
    }

    fn align(&mut self) {
        while self.bits % 32 != 0 {
            self.fixed(0, 1);
        }
    }

    pub fn begin(&mut self, id: u64) {
        self.fixed(1, self.width);
        self.variable(id, 8);
        self.variable(3, 4);
        self.align();
        self.open.push((self.bytes.len(), self.width));
        self.fixed(0, 32);
        self.width = 3;
    }

    pub fn end(&mut self) {
        self.fixed(0, self.width);
        self.align();
        let (at, width) = self.open.pop().unwrap();
        let words = ((self.bytes.len() - at) / 4 - 1) as u32;
        self.bytes[at..at + 4].copy_from_slice(&words.to_le_bytes());
        self.width = width;
    }

    pub fn record(&mut self, code: u64, values: &[u64]) {
        self.fixed(3, self.width);
        self.variable(code, 6);
        self.variable(values.len() as u64, 6);
        for &value in values {
            self.variable(value, 6);
        }
    }

    pub fn text(&mut self, code: u64, before: &[u64], text: &str) {
        let mut values = before.to_vec();
        values.extend(text.bytes().map(u64::from));
        self.record(code, &values);
    }
}

/// A number with its sign as the lowest bit.
pub(crate) fn signed(value: i64) -> u64 {
    match value < 0 {
        true => value.unsigned_abs() << 1 | 1,
        false => (value as u64) << 1,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Constant, Global, Instruction, Malformed, Metadata, Module, Type};
    use super::{Writer, signed};
    use crate::ir::Width;

    fn small_module() -> Vec<u8> {
        let mut writer = Writer::new();
        writer.begin(8);
        writer.record(1, &[1]);
        writer.begin(17);
        writer.record(1, &[3]);
        writer.record(7, &[32]);
        writer.record(3, &[]);
        writer.record(21, &[0, 0, 0]);
        writer.end();
        writer.record(8, &[2, 0, 0, 0]);
        writer.begin(11);
        writer.record(1, &[0]);
        writer.record(4, &[signed(-7)]);
        writer.end();
        writer.begin(15);
        writer.text(1, &[], "word");
        writer.record(2, &[0, 1]);
        writer.record(3, &[1, 0, 2]);
        writer.text(4, &[], "list");
        writer.record(10, &[2]);
        writer.end();
        writer.begin(12);
        writer.record(1, &[1]);
        writer.record(2, &[1, 2, 0]);
        writer.record(10, &[1]);
        writer.end();
        writer.begin(14);
        writer.text(1, &[0], "add");
        writer.end();
        writer.end();
        writer.bytes
    }

    #[test]
    fn a_module_reads_back() {
        let module = Module::read(&small_module(), &[]).unwrap();
        assert_eq!(module.types[1], Type::Float(Width::W32));
        assert_eq!(module.functions[0].name, "add");
        assert_eq!(
            module.globals[1],
            Global::Constant {
                of: 0,
                constant: Constant::Bits(-7i64 as u64)
            }
        );
        let steps = &module.functions[0].blocks[0];
        assert!(matches!(
            steps[0].instruction,
            Instruction::Binary { a: 2, b: 1, .. }
        ));
        assert_eq!(steps[0].result, Some(3));
        assert_eq!(steps[1].instruction, Instruction::Return(Some(3)));
        let list = module.named["list"][0];
        assert_eq!(
            module.metadata[list as usize],
            Metadata::Node(vec![Some(0), None, Some(1)])
        );
        assert_eq!(module.number(Some(1)), Some(-7i32 as u32));
        assert_eq!(module.text(Some(0)), Some("word"));
    }

    #[test]
    fn a_damaged_module_is_refused_and_never_panics() {
        let whole = small_module();
        assert_eq!(Module::read(&whole[..4], &[]).err(), Some(Malformed));
        for length in 0..whole.len() {
            let _ = Module::read(&whole[..length], &[]);
        }
        for bit in 0..8 * whole.len() {
            let mut damaged = whole.clone();
            damaged[bit / 8] ^= 1 << (bit % 8);
            let _ = Module::read(&damaged, &[]);
        }
    }
}
