//! What a vertex takes from memory, for shaders that fetch it themselves.

use crate::builder::Builder;
use crate::formulas::{field, from_normalised};
use crate::ir::{Access, Alu, Kind, Slot, Space, Value, Width};
use alloc::vec::Vec;

/// What the numbers of an attribute mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttributeKind {
    Float,
    /// From zero, or from minus one, to one.
    Normalised {
        is_signed: bool,
    },
    Whole {
        is_signed: bool,
    },
    /// Whole numbers that the shader takes as floats.
    Scaled {
        is_signed: bool,
    },
}

/// How wide the numbers of an attribute are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttributeLayout {
    Eight,
    Sixteen,
    ThirtyTwo,
    /// Three of ten bits and one of two in a word.
    Tens,
    /// Floats of eleven, eleven and ten bits in a word.
    Elevens,
}

impl AttributeLayout {
    /// The bytes of one number, or of all in a word.
    pub const fn bytes(self) -> u32 {
        match self {
            Self::Eight => 1,
            Self::Sixteen => 2,
            Self::ThirtyTwo | Self::Tens | Self::Elevens => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AttributeFormat {
    pub kind: AttributeKind,
    pub layout: AttributeLayout,
    pub components: u8,
    /// Whether blue comes first.
    pub is_reversed: bool,
}

/// An attribute of a vertex and where it is in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Attribute {
    pub slot: Slot,
    pub format: AttributeFormat,
    pub buffer: u8,
    /// Both in bytes, multiples of a component's.
    pub offset: u32,
    pub stride: u32,
    /// How many instances share an element, or none where each vertex has its own; zero where all
    /// instances share the first.
    pub instances: Option<u32>,
}

/// A buffer of vertices, as a shader knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VertexBuffer {
    /// 64 bits.
    pub address: Value,
    pub bytes: Value,
}

/// A number of an attribute as the shader takes it, out of the `bits` it was loaded with.
pub(crate) fn as_taken(
    builder: &mut Builder,
    word: Value,
    kind: AttributeKind,
    bits: Width,
) -> Value {
    let (is_signed, is_scaled) = match kind {
        AttributeKind::Whole { is_signed } => (is_signed, false),
        AttributeKind::Scaled { is_signed } => (is_signed, true),
        _ => return word,
    };
    let word = match bits != Width::W32 && is_signed {
        true => {
            let small = builder.alu_to(Alu::UToU, &[word], bits);
            builder.alu_to(Alu::SToS, &[small], Width::W32)
        }
        false => word,
    };
    match (is_scaled, is_signed) {
        (false, _) => word,
        (true, true) => builder.alu_to(Alu::SToF, &[word], Width::W32),
        (true, false) => builder.alu_to(Alu::UToF, &[word], Width::W32),
    }
}

/// The four numbers of a word of ten, ten, ten and two bits.
pub(crate) fn tens(builder: &mut Builder, word: Value, kind: AttributeKind) -> Vec<Value> {
    const PLACES: [(u32, u32); 4] = [(0, 10), (10, 10), (20, 10), (30, 2)];
    let (is_signed, is_normalised, is_whole) = match kind {
        AttributeKind::Float => (false, false, true),
        AttributeKind::Normalised { is_signed } => (is_signed, true, false),
        AttributeKind::Whole { is_signed } => (is_signed, false, true),
        AttributeKind::Scaled { is_signed } => (is_signed, false, false),
    };
    PLACES
        .iter()
        .map(|&(at, bits)| {
            let number = crate::formulas::field(builder, word, at, bits, is_signed);
            if is_whole {
                return number;
            }
            let conversion = if is_signed { Alu::SToF } else { Alu::UToF };
            let float = builder.alu_to(conversion, &[number], Width::W32);
            if !is_normalised {
                return float;
            }
            let most = (1u32 << (bits - u32::from(is_signed))) - 1;
            let scale = builder.float(1.0 / f64::from(most), Width::W32);
            let scaled = builder.fmul(float, scale);
            let least = builder.float(-1.0, Width::W32);
            builder.alu(Alu::FMax, &[scaled, least])
        })
        .collect()
}

/// The three floats of a word of eleven, eleven and ten bits.
fn elevens(builder: &mut Builder, word: Value) -> Vec<Value> {
    const PLACES: [(u32, u32); 3] = [(0, 11), (11, 11), (22, 10)];
    const HALF_BITS_BELOW_SIGN: u32 = 15;
    PLACES
        .iter()
        .map(|&(at, bits)| {
            let number = field(builder, word, at, bits, false);
            let up = builder.integer(HALF_BITS_BELOW_SIGN - bits);
            let half = builder.alu(Alu::ShiftLeft, &[number, up]);
            let half = builder.alu_to(Alu::UToU, &[half], Width::W16);
            builder.alu_to(Alu::FToF, &[half], Width::W32)
        })
        .collect()
}

const ACCESS: Access = Access {
    coherent: false,
    volatile: false,
    constant: true,
};

/// The numbers of `attribute` in element `element` of `buffer`, a word each; zeros past its
/// end.
pub(crate) fn fetch(
    builder: &mut Builder,
    attribute: &Attribute,
    buffer: VertexBuffer,
    element: Value,
) -> Vec<Value> {
    let format = attribute.format;
    let size = format.layout.bytes();
    let is_packed = matches!(
        format.layout,
        AttributeLayout::Tens | AttributeLayout::Elevens
    );
    let count = if is_packed {
        1
    } else {
        usize::from(format.components.clamp(1, 4))
    };
    let width = match format.layout {
        AttributeLayout::Eight => Width::W8,
        AttributeLayout::Sixteen => Width::W16,
        _ => Width::W32,
    };
    let start = builder.imul_constant(element, attribute.stride);
    let start = builder.iadd_constant(start, attribute.offset);
    let end = builder.iadd_constant(start, size * crate::ir::number(count));
    let is_past = builder.alu(Alu::ULess, &[buffer.bytes, end]);
    let is_there = builder.not(is_past);
    let far = builder.alu_to(Alu::UToU, &[start], Width::W64);
    let address = builder.iadd(buffer.address, far);
    let missing = builder.constant(0, width);
    let locals: Vec<_> = (0..count).map(|_| builder.local(width, 1)).collect();
    let first = builder.integer(0);
    for &local in &locals {
        builder.write_local(local, first, missing);
    }
    builder.begin_if(is_there);
    let read = Kind::Read {
        space: Space::Global,
        address,
        alignment: size,
        access: ACCESS,
    };
    let loaded = builder.several(read, width, count);
    for (&local, value) in locals.iter().zip(loaded) {
        builder.write_local(local, first, value);
    }
    builder.end();
    let numbers: Vec<Value> = locals
        .iter()
        .map(|&local| builder.read_local(local, first))
        .collect();
    let mut words = match format.layout {
        AttributeLayout::Tens => tens(builder, numbers[0], format.kind),
        AttributeLayout::Elevens => elevens(builder, numbers[0]),
        _ => numbers
            .into_iter()
            .map(|number| number_of(builder, number, format))
            .collect(),
    };
    if format.is_reversed && words.len() > 2 {
        words.swap(0, 2);
    }
    words
}

/// One number of an attribute as the shader takes it.
fn number_of(builder: &mut Builder, number: Value, format: AttributeFormat) -> Value {
    let width = builder.width(number);
    match (format.kind, width) {
        (AttributeKind::Float, Width::W16) => builder.alu_to(Alu::FToF, &[number], Width::W32),
        (_, Width::W32) if !matches!(format.kind, AttributeKind::Normalised { .. }) => {
            as_taken(builder, number, format.kind, width)
        }
        (AttributeKind::Normalised { is_signed }, _) => {
            let word = match width {
                Width::W32 => number,
                _ => builder.alu_to(Alu::UToU, &[number], Width::W32),
            };
            from_normalised(builder, word, 0, width.bits(), is_signed)
        }
        _ => {
            let word = builder.alu_to(Alu::UToU, &[number], Width::W32);
            as_taken(builder, word, format.kind, width)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate::{Group, Host, Memory, run};
    use crate::ir::{Shader, Stage};

    const AT: u32 = 0x100;

    struct Bytes {
        given: Vec<u8>,
        taken: Vec<u8>,
    }

    impl Host for Bytes {
        fn read(&mut self, _: Memory, address: u64, bytes: &mut [u8]) {
            let at = address as usize - AT as usize;
            bytes.copy_from_slice(&self.given[at..at + bytes.len()]);
        }

        fn write(&mut self, _: Memory, address: u64, bytes: &[u8]) {
            self.taken[address as usize..][..bytes.len()].copy_from_slice(bytes);
        }
    }

    fn fetched(format: AttributeFormat, given: &[u8], element: u32) -> Vec<u32> {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let attribute = Attribute {
            slot: 0,
            format,
            buffer: 0,
            offset: 4,
            stride: 8,
            instances: None,
        };
        let buffer = VertexBuffer {
            address: builder.constant(AT.into(), Width::W64),
            bytes: builder.integer(crate::ir::number(given.len())),
        };
        let element = builder.integer(element);
        let words = fetch(&mut builder, &attribute, buffer, element);
        for (at, &word) in (0u64..).step_by(4).zip(&words) {
            let address = builder.constant(at, Width::W64);
            builder.effect(Kind::Write {
                space: Space::Global,
                address,
                values: crate::ir::Few::new(&[word]),
                alignment: 4,
                access: Access::default(),
            });
        }
        let shader = builder.finish();
        crate::check::check(&shader).unwrap();
        let mut host = Bytes {
            given: given.to_vec(),
            taken: vec![0; 16],
        };
        run(&shader, Group::of(1), &[], &mut host).unwrap();
        host.taken[..words.len() * 4]
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes(word.try_into().unwrap()))
            .collect()
    }

    const fn format(
        kind: AttributeKind,
        layout: AttributeLayout,
        components: u8,
    ) -> AttributeFormat {
        AttributeFormat {
            kind,
            layout,
            components,
            is_reversed: false,
        }
    }

    #[test]
    fn numbers_of_all_layouts_are_what_the_shader_takes() {
        use AttributeKind::{Float, Normalised, Scaled, Whole};
        use AttributeLayout::{Eight, Elevens, Sixteen, Tens, ThirtyTwo};
        let one = 1f32.to_bits();
        let given = |word: u32| {
            let mut bytes = vec![0xEE; 16];
            bytes[12..].copy_from_slice(&word.to_le_bytes());
            bytes
        };
        let signed = true;
        for (kind, layout, components, word, known) in [
            (Float, ThirtyTwo, 1, one, vec![one]),
            (Float, Sixteen, 2, 0xC000_3C00, vec![one, (-2f32).to_bits()]),
            (
                Float,
                Elevens,
                3,
                0x3C0 | 0x3C0 << 11 | 0x1E0 << 22,
                vec![one; 3],
            ),
            (
                Normalised { is_signed: false },
                Eight,
                4,
                0x00FF_00FF,
                vec![one, 0, one, 0],
            ),
            (
                Normalised { is_signed: signed },
                Eight,
                2,
                0x807F,
                vec![one, (-1f32).to_bits()],
            ),
            (
                Whole { is_signed: signed },
                Eight,
                2,
                0x01FF,
                vec![u32::MAX, 1],
            ),
            (Whole { is_signed: false }, Sixteen, 1, 0xFFFF, vec![0xFFFF]),
            (Scaled { is_signed: false }, Eight, 1, 1, vec![one]),
            (
                Normalised { is_signed: false },
                Tens,
                4,
                0xC000_03FF,
                vec![one, 0, 0, one],
            ),
        ] {
            let found = fetched(format(kind, layout, components), &given(word), 1);
            assert_eq!(found, known, "{kind:?} {layout:?}");
        }
    }

    #[test]
    fn what_is_past_the_end_is_zero_and_blue_can_come_first() {
        let kind = AttributeKind::Whole { is_signed: false };
        let bytes = format(kind, AttributeLayout::Eight, 4);
        let given: Vec<u8> = (0..16).collect();
        assert_eq!(fetched(bytes, &given, 1), [12, 13, 14, 15]);
        assert_eq!(fetched(bytes, &given, 2), [0; 4]);
        let reversed = AttributeFormat {
            is_reversed: true,
            ..bytes
        };
        assert_eq!(fetched(reversed, &given, 0), [6, 5, 4, 7]);
    }
}
