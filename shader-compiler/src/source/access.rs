//! The parts of values and places: members, elements, and the numbers a name picks.

use super::assemble::Id;
use super::compile::Compiler;
use super::types::{BufferKind, Numeric, Scalar, Shape, Type};
use super::value::{Held, Operand, Pointer, Texel, code};
use super::{Dialect, Place, Result, fault};
use crate::spirv::numbers::decoration;
use alloc::rc::Rc;
use alloc::vec::Vec;

/// The numbers a name such as `xyz` or `_m01_m11` picks from a value like `whole`.
fn picks(name: &str, whole: Numeric, dialect: Dialect) -> Option<Vec<u8>> {
    if let Shape::Matrix { vectors, length } = whole.shape {
        if dialect == Dialect::Glsl {
            return None;
        }
        return name
            .strip_prefix('_')?
            .split('_')
            .map(|part| {
                let (digits, first) = match part.strip_prefix('m') {
                    Some(digits) => (digits, b'0'),
                    None => (part, b'1'),
                };
                let &[row, column] = digits.as_bytes() else {
                    return None;
                };
                let row = row.checked_sub(first).filter(|&row| row < vectors)?;
                let column = column
                    .checked_sub(first)
                    .filter(|&column| column < length)?;
                Some(row * length + column)
            })
            .collect();
    }
    let sets: &[&str] = match dialect {
        Dialect::Glsl => &["xyzw", "rgba", "stpq"],
        Dialect::Hlsl => &["xyzw", "rgba"],
    };
    if name.is_empty() || name.len() > 4 {
        return None;
    }
    sets.iter().find_map(|set| {
        name.chars()
            .map(|letter| {
                let place = set.find(letter)?;
                (place < whole.count() as usize).then_some(place as u8)
            })
            .collect()
    })
}

impl Compiler<'_> {
    /// What a `ConstantBuffer<T>` or a `TextureBuffer<T>` holds, in place of the buffer.
    pub fn opened(&self, operand: &Operand) -> Operand {
        let Type::Buffer(buffer) = &operand.of else {
            return operand.clone();
        };
        if !matches!(buffer.kind, BufferKind::Constants | BufferKind::Texture) {
            return operand.clone();
        }
        let (of, layout) = buffer.content();
        Operand {
            of,
            held: Held::Place(Pointer {
                layout: Some(layout),
                is_fixed: true,
                ..Pointer::new(operand.id())
            }),
        }
    }

    /// The member or the picked numbers called `name`.
    pub fn member(&mut self, whole: &Operand, name: &str, place: Place) -> Result<Operand> {
        let whole = self.opened(whole);
        if let Type::Struct(of) = &whole.of {
            let Some(index) = of.members.iter().position(|member| &*member.name == name) else {
                return fault(place, alloc::format!("'{}' has no '{name}'", of.name));
            };
            let member = &of.members[index];
            let number = crate::ir::number(index);
            return Ok(match &whole.held {
                Held::Parts(parts) => parts.get(index).cloned().unwrap_or(Operand::nothing()),
                Held::Place(pointer) => {
                    let first: u32 = of.members[..index]
                        .iter()
                        .map(|member| member.of.count().unwrap_or(0))
                        .sum();
                    let count = member.of.count().unwrap_or(0);
                    let step = self.module.number(number);
                    let id = self.chain(pointer.id, &[step]);
                    if pointer.layout.is_some() && matches!(member.of, Type::Array(_, None)) {
                        self.glsl.open_arrays.insert(id, (pointer.id, number));
                    }
                    Operand {
                        of: member.of.clone(),
                        held: Held::Place(Pointer {
                            id,
                            layout: pointer.layout.map(|layout| layout.of(member)),
                            parts: None,
                            known: slice(pointer.known.as_ref(), first, count),
                            is_fixed: pointer.is_fixed || member.marks.has("readonly"),
                        }),
                    }
                }
                Held::Value(..) => self.extracted(&whole, number, &member.of),
                _ => return fault(place, "this has no members"),
            });
        }
        let picked = whole
            .of
            .numeric()
            .and_then(|numeric| picks(name, numeric, self.dialect));
        match picked {
            Some(parts) => self.picked(&whole, &parts, place),
            None => fault(
                place,
                alloc::format!("'{}' has no '{name}'", whole.of.said()),
            ),
        }
    }

    /// The numbers `parts` of a vector or matrix, still a place when it was one.
    pub fn picked(&mut self, whole: &Operand, parts: &[u8], place: Place) -> Result<Operand> {
        let numeric = whole.numeric();
        let of = Type::vector(numeric.of, crate::ir::number(parts.len()));
        let Held::Place(pointer) = &whole.held else {
            let value = self.load(whole, place)?;
            return Ok(self.shuffled(&value, parts));
        };
        let (parts, numeric): (Rc<[u8]>, Numeric) = match &pointer.parts {
            Some((outer, numeric)) => (
                parts
                    .iter()
                    .map(|&part| outer[usize::from(part).min(outer.len() - 1)])
                    .collect(),
                *numeric,
            ),
            None => (Rc::from(parts), numeric),
        };
        let is_repeated = (1..parts.len()).any(|at| parts[..at].contains(&parts[at]));
        Ok(Operand {
            of,
            held: Held::Place(Pointer {
                parts: Some((parts, numeric)),
                is_fixed: pointer.is_fixed || is_repeated,
                ..pointer.clone()
            }),
        })
    }

    /// Element `index` of an array, a matrix, a vector or a buffer.
    pub fn element(&mut self, whole: &Operand, index: &Operand, place: Place) -> Result<Operand> {
        if let Type::Image(image) = whole.of {
            return self.texel(whole, image, index, None, place);
        }
        let known = index
            .known()
            .and_then(|bits| bits.first())
            .map(|&bits| bits as u32);
        if index.count() != 1 {
            return fault(place, "an index is a single number");
        }
        let index = match index.numeric().of {
            of if of.is_integer() => index.clone(),
            _ => self.recast(index, Scalar::Int),
        };
        let (of, length) = match &whole.of {
            Type::Array(element, length) => ((**element).clone(), *length),
            Type::Numeric(numeric) => match numeric.shape {
                Shape::Matrix { vectors, length } => (
                    Type::vector(numeric.of, length.into()),
                    Some(vectors.into()),
                ),
                Shape::Vector(count) => (Type::scalar(numeric.of), Some(count.into())),
                Shape::Scalar => return fault(place, "a single number has no elements"),
            },
            Type::Buffer(buffer) if !matches!(buffer.kind, BufferKind::Raw) => {
                let (content, layout) = buffer.content();
                let first = self.module.number(0);
                let id = self.chain(whole.id(), &[first, index.id()]);
                let Type::Array(element, _) = content else {
                    return fault(place, "this buffer has no elements");
                };
                return Ok(Operand {
                    of: (*element).clone(),
                    held: Held::Place(Pointer {
                        layout: Some(layout),
                        is_fixed: !buffer.is_writable,
                        ..Pointer::new(id)
                    }),
                });
            }
            other => {
                let text = alloc::format!("'{}' has no elements", other.said());
                return fault(place, text);
            }
        };
        if let (Some(index), Some(length)) = (known, length)
            && index >= length
        {
            return fault(
                place,
                alloc::format!("element {index} of {length} isn't there"),
            );
        }
        match &whole.held {
            Held::Parts(parts) => {
                let mut own = Vec::with_capacity(parts.len());
                for part in parts {
                    own.push(self.element(part, &index, place)?);
                }
                Ok(Operand {
                    of,
                    held: Held::Parts(own),
                })
            }
            Held::Place(Pointer {
                parts: Some((parts, numeric)),
                ..
            }) => match known {
                Some(index) => {
                    let inner = Operand {
                        of: Type::Numeric(*numeric),
                        held: match &whole.held {
                            Held::Place(pointer) => Held::Place(Pointer {
                                parts: None,
                                ..pointer.clone()
                            }),
                            held => held.clone(),
                        },
                    };
                    self.picked(&inner, &[parts[index as usize]], place)
                }
                None => {
                    let value = self.load(whole, place)?;
                    self.element(&value, &index, place)
                }
            },
            Held::Place(pointer) => {
                let number = known;
                if length.is_none() {
                    let least = self.lengths.entry(pointer.id).or_default();
                    let own = known.map_or(u32::MAX, |index| index.saturating_add(1));
                    *least = (*least).max(own);
                }
                let count = of.count().unwrap_or(0);
                let known = known.and_then(|index| {
                    slice(pointer.known.as_ref(), index.checked_mul(count)?, count)
                });
                let id = self.chain(pointer.id, &[index.id()]);
                if self.dialect == Dialect::Hlsl {
                    self.hlsl.parts.insert(id, (pointer.id, index.id(), number));
                    if self.hlsl.varied.contains(&index.id()) {
                        self.module.decorate(id, decoration::NON_UNIFORM, &[]);
                    }
                }
                Ok(Operand {
                    of,
                    held: Held::Place(Pointer {
                        id,
                        layout: pointer.layout,
                        parts: None,
                        known,
                        is_fixed: pointer.is_fixed,
                    }),
                })
            }
            Held::Value(..) => {
                if let Some(index) = known {
                    return Ok(self.extracted(whole, index, &of));
                }
                if matches!(
                    whole.of,
                    Type::Numeric(Numeric {
                        shape: Shape::Vector(_),
                        ..
                    })
                ) {
                    let operands = [whole.id(), index.id()];
                    return Ok(self.emitted(code::VECTOR_EXTRACT_DYNAMIC, of, &operands));
                }
                let copy = self.temporary(&whole.of);
                self.store(&copy, whole, place)?;
                let part = self.element(&copy, &index, place)?;
                self.load(&part, place)
            }
            _ => fault(place, "this has no elements"),
        }
    }

    /// The texel at `coordinates` of an image, with the level or the sample it is of.
    pub fn texel(
        &mut self,
        whole: &Operand,
        image: super::types::ImageType,
        coordinates: &Operand,
        sample: Option<Id>,
        place: Place,
    ) -> Result<Operand> {
        let of = Type::vector(Scalar::Int, image.coordinates());
        let coordinates = self.cast(coordinates, &of, place)?;
        Ok(Operand {
            of: Type::vector(image.of, image.components.into()),
            held: Held::Texel(Rc::new(Texel {
                image: whole.id(),
                of: image,
                coordinates: coordinates.id(),
                sample,
            })),
        })
    }
}

fn slice(known: Option<&Rc<[u64]>>, first: u32, count: u32) -> Option<Rc<[u64]>> {
    let first = first as usize;
    let end = first.checked_add(count as usize)?;
    known?.get(first..end).map(Rc::from)
}
