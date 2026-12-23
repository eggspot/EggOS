//! SPIR-V's types: how many scalars a value of each has, and where its parts are in memory.

use super::Error;
use super::module::{Id, Module, decoration};
use crate::ir::{Dimension, ImageShape, Number, TexelFormat, TexelKind, Width};
use alloc::vec::Vec;

/// The kinds of memory a pointer points to, by SPIR-V's numbers.
pub(crate) mod class {
    pub const UNIFORM_CONSTANT: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const UNIFORM: u32 = 2;
    pub const OUTPUT: u32 = 3;
    pub const WORKGROUP: u32 = 4;
    pub const PRIVATE: u32 = 6;
    pub const FUNCTION: u32 = 7;
    pub const PUSH_CONSTANT: u32 = 9;
    pub const IMAGE: u32 = 11;
    pub const STORAGE_BUFFER: u32 = 12;
    pub const PHYSICAL_STORAGE_BUFFER: u32 = 5349;
    pub const CALLABLE_DATA: u32 = 5328;
    pub const INCOMING_CALLABLE_DATA: u32 = 5329;
    pub const RAY_PAYLOAD: u32 = 5338;
    pub const HIT_ATTRIBUTE: u32 = 5339;
    pub const INCOMING_RAY_PAYLOAD: u32 = 5342;
    pub const SHADER_RECORD: u32 = 5343;
    pub const TASK_PAYLOAD: u32 = 5402;
}

/// How a matrix in memory is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MatrixLayout {
    pub stride: u32,
    pub is_row_major: bool,
}

/// A member of a struct.
#[derive(Debug, Clone, Copy)]
pub(super) struct Member {
    pub of: Id,
    pub offset: u32,
    pub matrix: Option<MatrixLayout>,
}

/// An image type.
#[derive(Debug, Clone, Copy)]
pub(super) struct ImageType {
    pub shape: ImageShape,
    pub number: Number,
    pub is_storage: bool,
    /// Reads the attachment being drawn to, at the fragment's own place.
    pub is_attachment: bool,
    pub format: Option<TexelFormat>,
}

#[derive(Debug, Clone)]
pub(super) enum Type {
    Void,
    Scalar {
        width: Width,
        is_float: bool,
        is_signed: bool,
    },
    Vector {
        element: Id,
        count: u32,
    },
    Matrix {
        column: Id,
        count: u32,
    },
    Array {
        element: Id,
        /// `None` when it goes on to the end of its buffer.
        length: Option<u32>,
        stride: u32,
    },
    Struct(Vec<Member>),
    Pointer {
        class: u32,
        to: Id,
    },
    Image(ImageType),
    Sampler,
    SampledImage(ImageType),
    AccelerationStructure,
    RayQuery,
    Function,
}

#[derive(Debug, Clone)]
struct Entry {
    of: Type,
    /// How many scalars a value has.
    count: u32,
    /// How many types are inside, each as often as it is used.
    weight: u32,
    depth: u32,
}

/// The types of a module by their ids. A type names only types before it, so none contains
/// itself.
#[derive(Debug)]
pub(super) struct Types {
    all: Vec<Option<Entry>>,
}

const MOST_SCALARS: u32 = 1 << 20;
const MOST_INSIDE: u32 = 1 << 16;
const MOST_DEPTH: u32 = 64;

fn format_of(number: u32) -> Option<TexelFormat> {
    use TexelKind::{Float, Signed, SignedNormalised, Unsigned, UnsignedNormalised};
    let (components, bits, kind) = match number {
        1 => (4, 32, Float),
        2 => (4, 16, Float),
        3 => (1, 32, Float),
        4 => (4, 8, UnsignedNormalised),
        5 => (4, 8, SignedNormalised),
        6 => (2, 32, Float),
        7 => (2, 16, Float),
        8 => (3, 11, Float),
        9 => (1, 16, Float),
        10 => (4, 16, UnsignedNormalised),
        11 => (4, 10, UnsignedNormalised),
        12 => (2, 16, UnsignedNormalised),
        13 => (2, 8, UnsignedNormalised),
        14 => (1, 16, UnsignedNormalised),
        15 => (1, 8, UnsignedNormalised),
        16 => (4, 16, SignedNormalised),
        17 => (2, 16, SignedNormalised),
        18 => (2, 8, SignedNormalised),
        19 => (1, 16, SignedNormalised),
        20 => (1, 8, SignedNormalised),
        21 => (4, 32, Signed),
        22 => (4, 16, Signed),
        23 => (4, 8, Signed),
        24 => (1, 32, Signed),
        25 => (2, 32, Signed),
        26 => (2, 16, Signed),
        27 => (2, 8, Signed),
        28 => (1, 16, Signed),
        29 => (1, 8, Signed),
        30 => (4, 32, Unsigned),
        31 => (4, 16, Unsigned),
        32 => (4, 8, Unsigned),
        33 => (1, 32, Unsigned),
        34 => (4, 10, Unsigned),
        35 => (2, 32, Unsigned),
        36 => (2, 16, Unsigned),
        37 => (2, 8, Unsigned),
        38 => (1, 16, Unsigned),
        39 => (1, 8, Unsigned),
        40 => (1, 64, Unsigned),
        41 => (1, 64, Signed),
        _ => return None,
    };
    Some(TexelFormat {
        components,
        bits,
        kind,
    })
}

impl Types {
    pub fn new(bound: u32) -> Self {
        Self {
            all: alloc::vec![None; bound as usize],
        }
    }

    pub fn insert(&mut self, id: Id, of: Type) -> Result<(), Error> {
        let (mut count, mut weight, mut depth) = (0u32, 1u32, 0);
        let mut hold = |entry: &Entry, times: u32| -> Result<(), Error> {
            count = entry
                .count
                .checked_mul(times)
                .and_then(|inside| count.checked_add(inside))
                .filter(|&count| count <= MOST_SCALARS)
                .ok_or(Error::TooLarge)?;
            weight = weight.saturating_add(entry.weight);
            depth = depth.max(entry.depth + 1);
            match weight <= MOST_INSIDE && depth <= MOST_DEPTH {
                true => Ok(()),
                false => Err(Error::TooLarge),
            }
        };
        match &of {
            Type::Vector { element, count } => hold(self.entry(*element)?, *count)?,
            Type::Matrix { column, count } => hold(self.entry(*column)?, *count)?,
            Type::Array {
                element, length, ..
            } => hold(self.entry(*element)?, length.unwrap_or(0))?,
            Type::Struct(members) => {
                for member in members {
                    hold(self.entry(member.of)?, 1)?;
                }
            }
            Type::Void => {}
            _ => count = 1,
        }
        let place = self.all.get_mut(id as usize).ok_or(Error::Malformed)?;
        let is_free = place
            .as_ref()
            .is_none_or(|entry| matches!(entry.of, Type::Pointer { to: 0, .. }));
        if !is_free {
            return Err(Error::Malformed);
        }
        *place = Some(Entry {
            of,
            count,
            weight,
            depth,
        });
        Ok(())
    }

    fn entry(&self, id: Id) -> Result<&Entry, Error> {
        self.all
            .get(id as usize)
            .and_then(Option::as_ref)
            .ok_or(Error::Malformed)
    }

    pub fn get(&self, id: Id) -> Result<&Type, Error> {
        self.entry(id).map(|entry| &entry.of)
    }

    /// The width of a scalar type, or of a vector's elements.
    pub fn width(&self, id: Id) -> Result<Width, Error> {
        match *self.get(id)? {
            Type::Scalar { width, .. } => Ok(width),
            Type::Vector { element, .. } => self.width(element),
            Type::Matrix { column, .. } => self.width(column),
            Type::Pointer {
                class: class::PHYSICAL_STORAGE_BUFFER,
                ..
            } => Ok(Width::W64),
            _ => Err(Error::Malformed),
        }
    }

    /// Whether a scalar, or a vector's elements, are floats, and else whether they are signed.
    pub fn number(&self, id: Id) -> Result<(bool, bool), Error> {
        match *self.get(id)? {
            Type::Scalar {
                is_float,
                is_signed,
                ..
            } => Ok((is_float, is_signed)),
            Type::Vector { element, .. } => self.number(element),
            Type::Matrix { column, .. } => self.number(column),
            _ => Ok((false, false)),
        }
    }

    /// The type of part `index` of a composite.
    pub fn part(&self, id: Id, index: u32) -> Result<Id, Error> {
        match self.get(id)? {
            Type::Vector { element, .. } | Type::Array { element, .. } => Ok(*element),
            Type::Matrix { column, .. } => Ok(*column),
            Type::Struct(members) => members
                .get(index as usize)
                .map(|member| member.of)
                .ok_or(Error::Malformed),
            _ => Err(Error::Malformed),
        }
    }

    /// How many parts a composite has.
    pub fn parts(&self, id: Id) -> Result<u32, Error> {
        match self.get(id)? {
            Type::Vector { count, .. } | Type::Matrix { count, .. } => Ok(*count),
            Type::Array {
                length: Some(length),
                ..
            } => Ok(*length),
            Type::Struct(members) => u32::try_from(members.len()).map_err(|_| Error::Malformed),
            _ => Err(Error::Malformed),
        }
    }

    /// The widths of the scalars a value of this type is made of, in order.
    pub fn scalars(&self, id: Id) -> Result<Vec<Width>, Error> {
        let mut widths = Vec::new();
        self.add_scalars(id, &mut widths)?;
        Ok(widths)
    }

    /// The type inside the arrays around it.
    pub fn without_arrays(&self, mut id: Id) -> Result<Id, Error> {
        while let Type::Array { element, .. } = *self.get(id)? {
            id = element;
        }
        Ok(id)
    }

    fn add_scalars(&self, id: Id, widths: &mut Vec<Width>) -> Result<(), Error> {
        match self.get(id)? {
            Type::Void => Ok(()),
            Type::Scalar { width, .. } => {
                widths.push(*width);
                Ok(())
            }
            Type::Pointer {
                class: class::PHYSICAL_STORAGE_BUFFER,
                ..
            } => {
                widths.push(Width::W64);
                Ok(())
            }
            Type::Struct(members) => members
                .iter()
                .try_for_each(|member| self.add_scalars(member.of, widths)),
            Type::Vector { .. } | Type::Matrix { .. } | Type::Array { .. } => {
                let element = self.part(id, 0)?;
                (0..self.parts(id)?).try_for_each(|_| self.add_scalars(element, widths))
            }
            _ => Err(Error::Malformed),
        }
    }

    /// How many scalars a value of this type has.
    pub fn count(&self, id: Id) -> Result<u32, Error> {
        self.entry(id).map(|entry| entry.count)
    }

    /// The width and number of the scalars of a type that is read and written as one.
    pub fn leaf(&self, id: Id) -> Result<Option<(Width, u32)>, Error> {
        Ok(match *self.get(id)? {
            Type::Scalar { width, .. } => Some((width, 1)),
            Type::Vector { element, count } => Some((self.width(element)?, count)),
            Type::Pointer {
                class: class::PHYSICAL_STORAGE_BUFFER,
                ..
            } => Some((Width::W64, 1)),
            _ => None,
        })
    }

    /// The scalars before part `index` of a composite.
    pub fn first_scalar(&self, id: Id, index: u32) -> Result<u32, Error> {
        match self.get(id)? {
            Type::Struct(members) => members
                .iter()
                .take(index as usize)
                .try_fold(0, |sum, member| Ok(sum + self.count(member.of)?)),
            _ => index
                .checked_mul(self.count(self.part(id, 0)?)?)
                .ok_or(Error::Malformed),
        }
    }

    /// The bytes a value takes in memory, up to its last one.
    pub fn bytes(&self, id: Id, matrix: Option<MatrixLayout>) -> Result<u32, Error> {
        let bytes = match self.get(id)? {
            Type::Scalar { width, .. } => width.bytes(),
            Type::Pointer { .. } => Width::W64.bytes(),
            Type::Vector { element, count } => self.width(*element)?.bytes() * count,
            Type::Matrix { column, count } => match matrix {
                Some(MatrixLayout {
                    stride,
                    is_row_major: true,
                }) => stride
                    .checked_mul(self.parts(*column)?)
                    .ok_or(Error::Malformed)?,
                Some(MatrixLayout { stride, .. }) => {
                    stride.checked_mul(*count).ok_or(Error::Malformed)?
                }
                None => self.bytes(*column, None)? * count,
            },
            Type::Array { length, stride, .. } => stride
                .checked_mul(length.unwrap_or(0))
                .ok_or(Error::Malformed)?,
            Type::Struct(members) => members.iter().try_fold(0u32, |most, member| {
                let end = member
                    .offset
                    .checked_add(self.bytes(member.of, member.matrix)?)
                    .ok_or(Error::Malformed)?;
                Ok(most.max(end))
            })?,
            _ => 0,
        };
        Ok(bytes)
    }

    /// The largest scalar in a type, which its place in memory is a multiple of when nothing
    /// says more.
    pub fn alignment(&self, id: Id) -> Result<u32, Error> {
        Ok(match self.get(id)? {
            Type::Struct(members) => members.iter().try_fold(1, |most: u32, member| {
                Ok(most.max(self.alignment(member.of)?))
            })?,
            Type::Vector { .. } | Type::Matrix { .. } | Type::Array { .. } => {
                self.alignment(self.part(id, 0)?)?
            }
            _ => self.bytes(id, None)?.max(1),
        })
    }

    /// The bytes from one array element to the next, when the module doesn't say.
    pub fn natural_stride(&self, element: Id) -> Result<u32, Error> {
        self.bytes(element, None)?
            .checked_next_multiple_of(self.alignment(element)?)
            .ok_or(Error::Malformed)
    }

    /// The members of struct `id`, placed as the module says or one after another.
    pub fn members(&self, module: &Module<'_>, id: Id, types: &[Id]) -> Result<Vec<Member>, Error> {
        let mut end = 0u32;
        let mut members = Vec::with_capacity(types.len());
        for (index, &of) in (0..).zip(types) {
            let stride = module.number(id, Some(index), decoration::MATRIX_STRIDE);
            let matrix = stride.map(|stride| MatrixLayout {
                stride,
                is_row_major: module.has(id, Some(index), decoration::ROW_MAJOR),
            });
            let is_opaque = matches!(
                self.get(of),
                Ok(Type::Image(_)
                    | Type::Sampler
                    | Type::SampledImage(_)
                    | Type::AccelerationStructure)
                    | Err(_)
            );
            let offset = match module.number(id, Some(index), decoration::OFFSET) {
                Some(offset) => offset,
                None if is_opaque => end,
                None => end
                    .checked_next_multiple_of(self.alignment(of)?)
                    .ok_or(Error::Malformed)?,
            };
            if !is_opaque {
                end = offset
                    .checked_add(self.bytes(of, matrix)?)
                    .ok_or(Error::Malformed)?;
            }
            members.push(Member { of, offset, matrix });
        }
        Ok(members)
    }
}

/// The image type `OpTypeImage`'s words after its sampled type say; its texels are `number`.
pub(super) fn image_type(words: &[u32], number: Number) -> Result<ImageType, Error> {
    let &[
        dimension,
        _depth,
        arrayed,
        multisampled,
        sampled,
        format,
        ..,
    ] = words
    else {
        return Err(Error::Malformed);
    };
    let is_attachment = dimension == 6;
    let shape = ImageShape {
        dimension: match dimension {
            0 => Dimension::One,
            1 | 4 | 6 => Dimension::Two,
            2 => Dimension::Three,
            3 => Dimension::Cube,
            5 => Dimension::Buffer,
            _ => return Err(Error::Malformed),
        },
        arrayed: arrayed != 0 || is_attachment,
        multisampled: multisampled != 0,
    };
    Ok(ImageType {
        shape,
        number,
        is_storage: sampled == 2 && !is_attachment,
        is_attachment,
        format: format_of(format),
    })
}
