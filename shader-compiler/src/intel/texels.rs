//! The formats of storage images the hardware doesn't convert: the shader reads and writes
//! their bits as whole numbers and does the rest itself.

use super::Generation;
use crate::builder::Builder;
use crate::formulas::{field, from_half_bits, from_normalised, to_half_bits, to_normalised};
use crate::ir::{Alu, ImageAccess, Kind, Number, Shader, TexelFormat, TexelKind, Value, Width};
use crate::passes::rewrite::{Rewriter, rewrite};
use alloc::boxed::Box;
use alloc::vec::Vec;

/// How the surface of a storage image is described to the hardware, by its texels' format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SurfaceTexel {
    /// As the format is.
    Same,
    /// As unsigned numbers of the same bits.
    Unsigned,
    /// As one unsigned number of 32 bits.
    OneWord,
}

/// The format a driver gives the surface of a storage image whose shaders name `format`.
pub const fn surface_texel(generation: Generation, format: TexelFormat) -> SurfaceTexel {
    let is_normalised = matches!(
        format.kind,
        TexelKind::UnsignedNormalised | TexelKind::SignedNormalised
    );
    match format.bits {
        10 | 11 if (generation as u8) < Generation::Gfx12Half as u8 => SurfaceTexel::OneWord,
        8 | 16 if generation.is_nine() && is_normalised => SurfaceTexel::Unsigned,
        _ => SurfaceTexel::Same,
    }
}

/// Where the components of a texel in one word are, with their bits.
const fn places(bits: u8) -> &'static [(u32, u32)] {
    match bits {
        10 => &[(0, 10), (10, 10), (20, 10), (30, 2)],
        _ => &[(0, 11), (11, 11), (22, 10)],
    }
}

struct Texels {
    generation: Generation,
}

/// The conversion of the texels of `shader` that its GPU leaves to it.
pub(super) fn convert_texels(shader: &mut Shader, generation: Generation) {
    let mut is_needed = false;
    shader.body.for_each(&mut |operation| {
        if let Kind::ReadImage(access) | Kind::WriteImage(access, _) = &operation.kind {
            is_needed |= access
                .format
                .is_some_and(|format| surface_texel(generation, format) != SurfaceTexel::Same);
        }
    });
    if is_needed {
        rewrite(shader, &mut Texels { generation });
    }
}

/// The float whose upper bits an 11- or 10-bit one without a sign has.
fn float_of(builder: &mut Builder, word: Value, at: u32, bits: u32) -> Value {
    const HALF_WITHOUT_SIGN: u32 = 15;
    let small = field(builder, word, at, bits, false);
    let by = builder.integer(HALF_WITHOUT_SIGN - bits);
    let half = builder.alu(Alu::ShiftLeft, &[small, by]);
    from_half_bits(builder, half, 0)
}

/// The bits of such a float, with what is below zero as zero.
fn small_float(builder: &mut Builder, value: Value, bits: u32) -> Value {
    const HALF_WITHOUT_SIGN: u32 = 15;
    let zero = builder.float(0.0, Width::W32);
    let is_below = builder.alu(Alu::FLess, &[value, zero]);
    let kept = builder.select(is_below, zero, value);
    let half = to_half_bits(builder, kept);
    field(builder, half, HALF_WITHOUT_SIGN - bits, bits, false)
}

/// The number that `bits` bits from `at` on stand for, as a word.
fn unpacked(builder: &mut Builder, word: Value, (at, bits): (u32, u32), kind: TexelKind) -> Value {
    match kind {
        TexelKind::Float => float_of(builder, word, at, bits),
        TexelKind::UnsignedNormalised => from_normalised(builder, word, at, bits, false),
        TexelKind::SignedNormalised => from_normalised(builder, word, at, bits, true),
        TexelKind::Unsigned => field(builder, word, at, bits, false),
        TexelKind::Signed => field(builder, word, at, bits, true),
    }
}

/// The lowest `bits` bits that stand for a word.
fn packed(builder: &mut Builder, value: Value, bits: u32, kind: TexelKind) -> Value {
    match kind {
        TexelKind::Float => small_float(builder, value, bits),
        TexelKind::UnsignedNormalised => to_normalised(builder, value, bits, false),
        TexelKind::SignedNormalised => to_normalised(builder, value, bits, true),
        TexelKind::Unsigned => {
            let most = builder.integer((1 << bits) - 1);
            builder.alu(Alu::UMin, &[value, most])
        }
        TexelKind::Signed => {
            let most = (1 << (bits - 1)) - 1;
            let [least, most] = [!most, most].map(|bound| builder.integer(bound));
            let kept = builder.alu(Alu::SMax, &[value, least]);
            let kept = builder.alu(Alu::SMin, &[kept, most]);
            field(builder, kept, 0, bits, false)
        }
    }
}

fn widened(builder: &mut Builder, value: Value, number: Number) -> Value {
    crate::passes::hardware::as_word(builder, value, number)
}

impl Texels {
    fn converted(&self, access: &ImageAccess) -> Option<(TexelFormat, bool)> {
        let format = access.format?;
        match surface_texel(self.generation, format) {
            SurfaceTexel::Same => None,
            SurfaceTexel::Unsigned => Some((format, false)),
            SurfaceTexel::OneWord => Some((format, true)),
        }
    }

    fn as_numbers(access: &ImageAccess) -> ImageAccess {
        ImageAccess {
            number: Number::Unsigned,
            format: None,
            ..access.clone()
        }
    }
}

impl Rewriter for Texels {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::WriteImage(access, values) = kind else {
            return Some(kind);
        };
        let Some((format, is_one_word)) = self.converted(&access) else {
            return Some(Kind::WriteImage(access, values));
        };
        let words: Vec<Value> = values
            .as_slice()
            .iter()
            .map(|&value| widened(builder, value, access.number))
            .collect();
        let numbers = Box::new(Self::as_numbers(&access));
        if !is_one_word {
            let bits = format.bits.into();
            let parts: Vec<Value> = words
                .iter()
                .map(|&word| packed(builder, word, bits, format.kind))
                .collect();
            return Some(Kind::WriteImage(numbers, crate::ir::Few::new(&parts)));
        }
        let mut whole: Option<Value> = None;
        for (&word, &(at, bits)) in words.iter().zip(places(format.bits)) {
            let part = packed(builder, word, bits, format.kind);
            let by = builder.integer(at);
            let part = builder.alu(Alu::ShiftLeft, &[part, by]);
            whole = Some(match whole {
                Some(before) => builder.alu(Alu::Or, &[before, part]),
                None => part,
            });
        }
        let whole = whole?;
        Some(Kind::WriteImage(numbers, crate::ir::Few::new(&[whole])))
    }

    fn replace(
        &mut self,
        builder: &mut Builder,
        kind: &Kind,
        widths: &[Width],
    ) -> Option<Vec<Value>> {
        let Kind::ReadImage(access) = kind else {
            return None;
        };
        let (format, is_one_word) = self.converted(access)?;
        let count = if is_one_word { 1 } else { widths.len() };
        let numbers = Kind::ReadImage(Box::new(Self::as_numbers(access)));
        let read = builder.several(numbers, Width::W32, count);
        let one = match access.number {
            Number::Float => builder.float(1.0, Width::W32),
            _ => builder.integer(1),
        };
        let zero = builder.integer(0);
        let is_float = access.number == Number::Float;
        let mut values = Vec::with_capacity(widths.len());
        for (index, &width) in widths.iter().enumerate() {
            let place = match is_one_word {
                true => places(format.bits)
                    .get(index)
                    .map(|&place| (read[0], place)),
                false => (index < usize::from(format.components))
                    .then(|| (read[index], (0, format.bits.into()))),
            };
            let word = match place {
                Some((word, place)) => unpacked(builder, word, place, format.kind),
                None if index == 3 => one,
                None => zero,
            };
            let value = crate::passes::hardware::from_word(builder, word, width, is_float);
            values.push(value);
        }
        Some(values)
    }
}
