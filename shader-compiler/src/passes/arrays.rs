//! Puts the arrays that stayed arrays in memory: the ones that only ever hold constants beside
//! the shader's code, the others in each invocation's own memory.

use super::rewrite::{Rewriter, rewrite};
use crate::builder::Builder;
use crate::ir::{Access, Alu, Kind, Region, Shader, Space, Value, Width};
use alloc::vec::Vec;

const ALIGNMENT: u32 = 4;

#[derive(Clone, Copy)]
struct Home {
    space: Space,
    offset: u32,
    width: Width,
    length: u32,
}

struct Arrays {
    homes: Vec<Home>,
}

/// The bytes an element takes, in memory that is read by words at the least.
const fn stride(width: Width) -> u32 {
    width.bytes().next_multiple_of(ALIGNMENT)
}

/// What an array holds from before its first read on, when only constants are ever written to
/// it.
#[derive(Clone)]
enum Contents {
    Known(Vec<u64>),
    Changing,
}

struct Reader<'a> {
    constants: &'a [Option<u64>],
    contents: Vec<Contents>,
    is_read: Vec<bool>,
}

impl Reader<'_> {
    fn region(&mut self, region: &Region, is_start: bool) {
        for operation in &region.operations {
            match &operation.kind {
                Kind::ReadLocal { local, .. } => self.is_read[local.0 as usize] = true,
                Kind::WriteLocal {
                    local,
                    index,
                    value,
                } => {
                    let place = local.0 as usize;
                    let known = |value: Value| self.constants[value.index()];
                    let written = known(*index)
                        .and_then(|index| usize::try_from(index).ok())
                        .zip(known(*value))
                        .filter(|_| is_start && !self.is_read[place]);
                    match (&mut self.contents[place], written) {
                        (Contents::Known(values), Some((index, value))) => {
                            if let Some(kept) = values.get_mut(index) {
                                *kept = value;
                            }
                        }
                        (contents, _) => *contents = Contents::Changing,
                    }
                }
                _ => {}
            }
            for inside in operation.kind.regions() {
                self.region(inside, false);
            }
        }
    }
}

/// Leaves no array in `shader`.
pub fn place_arrays(shader: &mut Shader) {
    if shader.locals.is_empty() {
        return;
    }
    let constants = shader.constants();
    let mut reader = Reader {
        constants: &constants,
        contents: shader
            .locals
            .iter()
            .map(|array| Contents::Known(alloc::vec![0; array.length as usize]))
            .collect(),
        is_read: alloc::vec![false; shader.locals.len()],
    };
    reader.region(&shader.body, true);
    let contents = reader.contents;
    let mut homes = Vec::with_capacity(contents.len());
    for (array, contents) in core::mem::take(&mut shader.locals)
        .into_iter()
        .zip(contents)
    {
        let bytes = stride(array.width);
        let (space, offset) = match contents {
            Contents::Known(values) => {
                let aligned = shader.constant_data.len().next_multiple_of(8);
                shader.constant_data.resize(aligned, 0);
                for value in values {
                    let bits = value.to_le_bytes();
                    shader
                        .constant_data
                        .extend_from_slice(&bits[..bytes as usize]);
                }
                (Space::Constants, crate::ir::number(aligned))
            }
            Contents::Changing => {
                let offset = shader.scratch_bytes.next_multiple_of(bytes);
                shader.scratch_bytes = offset + bytes * array.length;
                (Space::Scratch, offset)
            }
        };
        homes.push(Home {
            space,
            offset,
            width: array.width,
            length: array.length,
        });
    }
    rewrite(shader, &mut Arrays { homes });
}

impl Arrays {
    fn address(builder: &mut Builder, home: Home, index: Value) -> Value {
        let last = builder.integer(home.length.saturating_sub(1));
        let index = builder.alu_to(Alu::UToU, &[index], Width::W32);
        let index = builder.alu(Alu::UMin, &[index, last]);
        let offset = builder.imul_constant(index, stride(home.width));
        builder.iadd_constant(offset, home.offset)
    }

    const fn alignment(home: Home) -> u32 {
        let bytes = stride(home.width);
        if bytes < 8 { bytes } else { 8 }
    }
}

impl Rewriter for Arrays {
    fn rewrite(&mut self, builder: &mut Builder, kind: Kind) -> Option<Kind> {
        let Kind::WriteLocal {
            local,
            index,
            value,
        } = kind
        else {
            return Some(kind);
        };
        let home = self.homes[local.0 as usize];
        if home.space == Space::Constants {
            return None;
        }
        let address = Self::address(builder, home, index);
        let value = match home.width {
            Width::W32 | Width::W64 => value,
            _ => builder.alu_to(Alu::UToU, &[value], Width::W32),
        };
        Some(Kind::Write {
            space: home.space,
            address,
            values: crate::ir::Few::new(&[value]),
            alignment: Self::alignment(home),
            access: Access::default(),
        })
    }

    fn replace(&mut self, builder: &mut Builder, kind: &Kind, _: &[Width]) -> Option<Vec<Value>> {
        let &Kind::ReadLocal { local, index } = kind else {
            return None;
        };
        let home = self.homes[local.0 as usize];
        let address = Self::address(builder, home, index);
        let kind = Kind::Read {
            space: home.space,
            address,
            alignment: Self::alignment(home),
            access: Access {
                constant: home.space == Space::Constants,
                ..Access::default()
            },
        };
        let value = match home.width {
            Width::W32 | Width::W64 => builder.one(kind, home.width),
            Width::Bool => {
                let word = builder.one(kind, Width::W32);
                builder.is_nonzero(word)
            }
            width => {
                let word = builder.one(kind, Width::W32);
                builder.alu_to(Alu::UToU, &[word], width)
            }
        };
        Some(alloc::vec![value])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate::{compute_words, read_word, write_word};
    use crate::ir::Stage;

    #[test]
    fn arrays_of_constants_go_beside_the_code_and_the_others_in_scratch() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let chosen = read_word(&mut builder, 0);
        let known = builder.local(Width::W16, 3);
        let wide = builder.local(Width::W64, 3);
        let truths = builder.local(Width::Bool, 3);
        for index in 0..3 {
            let place = builder.integer(index);
            let value = builder.constant(u64::from(100 + index), Width::W16);
            builder.write_local(known, place, value);
            let value = builder.alu_to(Alu::Join, &[place, chosen], Width::W64);
            builder.write_local(wide, place, value);
            let is_chosen = builder.alu(Alu::IEqual, &[place, chosen]);
            builder.write_local(truths, place, is_chosen);
        }
        let small = builder.read_local(known, chosen);
        let small = builder.alu_to(Alu::UToU, &[small], Width::W32);
        let both = builder.read_local(wide, chosen);
        let halves = [Alu::Low, Alu::High].map(|half| builder.alu_to(half, &[both], Width::W32));
        let truth = builder.read_local(truths, chosen);
        let truth = builder.alu_to(Alu::UToU, &[truth], Width::W32);
        for (place, value) in (0..).zip([small, halves[0], halves[1], truth]) {
            write_word(&mut builder, place, value);
        }
        let shader = builder.finish();
        let mut placed = shader.clone();
        place_arrays(&mut placed);
        crate::check::check(&placed).unwrap();
        assert!(placed.locals.is_empty());
        assert_eq!(placed.constant_data.len(), 12);
        assert_eq!(placed.scratch_bytes, 3 * 8 + 3 * 4);
        for chosen in 0..3 {
            let expected = [100 + chosen, chosen, chosen, 1];
            assert_eq!(compute_words(&shader, &[chosen], 4), expected);
            assert_eq!(compute_words(&placed, &[chosen], 4), expected);
        }
    }

    #[test]
    fn an_array_read_before_it_is_written_is_no_constant() {
        let mut builder = Builder::new(Shader::new(Stage::Compute));
        let array = builder.local(Width::W32, 2);
        let zero = builder.integer(0);
        let before = builder.read_local(array, zero);
        let nine = builder.integer(9);
        builder.write_local(array, zero, nine);
        write_word(&mut builder, 0, before);
        let mut shader = builder.finish();
        place_arrays(&mut shader);
        assert!(shader.constant_data.is_empty());
        assert_eq!(shader.scratch_bytes, 8);
    }
}
