//! The types of both languages, and where the parts of a value lie in memory.

use super::tree::{FunctionSyntax, Name, Semantic};
use crate::ir::Width;
use alloc::rc::Rc;
use alloc::vec::Vec;

/// What one number is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scalar {
    Bool,
    Int8,
    Uint8,
    Int16,
    Uint16,
    Int,
    Uint,
    Int64,
    Uint64,
    Half,
    Float,
    Double,
}

impl Scalar {
    /// Its bits when it is computed with.
    pub fn width(self) -> Width {
        match self {
            Self::Bool => Width::Bool,
            Self::Int8 | Self::Uint8 => Width::W8,
            Self::Int16 | Self::Uint16 | Self::Half => Width::W16,
            Self::Int | Self::Uint | Self::Float => Width::W32,
            Self::Int64 | Self::Uint64 | Self::Double => Width::W64,
        }
    }

    /// Whether it is a float.
    pub fn is_float(self) -> bool {
        matches!(self, Self::Half | Self::Float | Self::Double)
    }

    /// Whether it is an integer with a sign.
    pub fn is_signed(self) -> bool {
        matches!(self, Self::Int8 | Self::Int16 | Self::Int | Self::Int64)
    }

    /// Whether it is an integer.
    pub fn is_integer(self) -> bool {
        !self.is_float() && self != Self::Bool
    }

    /// The integer with a sign as wide as this one.
    pub(crate) fn signed(self) -> Self {
        match self {
            Self::Uint8 => Self::Int8,
            Self::Uint16 | Self::Half => Self::Int16,
            Self::Uint | Self::Float => Self::Int,
            Self::Uint64 | Self::Double => Self::Int64,
            other => other,
        }
    }

    /// The integer without a sign as wide as this one.
    pub(crate) fn unsigned(self) -> Self {
        match self.signed() {
            Self::Int8 => Self::Uint8,
            Self::Int16 => Self::Uint16,
            Self::Int => Self::Uint,
            Self::Int64 => Self::Uint64,
            other => other,
        }
    }

    /// The bytes it takes in memory; a truth value takes four.
    pub(crate) fn bytes(self) -> u32 {
        match self {
            Self::Bool => 4,
            other => other.width().bytes(),
        }
    }
}

/// How the numbers of a value are arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Shape {
    Scalar,
    Vector(u8),
    /// `vectors` of `length`: GLSL's columns, HLSL's rows.
    Matrix {
        vectors: u8,
        length: u8,
    },
}

/// A scalar, a vector or a matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Numeric {
    pub of: Scalar,
    pub shape: Shape,
}

impl Numeric {
    /// A vector of `count`, or a scalar for one.
    pub fn vector(of: Scalar, count: u32) -> Self {
        Self {
            of,
            shape: match count {
                0 | 1 => Shape::Scalar,
                count => Shape::Vector(count.min(255) as u8),
            },
        }
    }

    /// How many numbers it has.
    pub fn count(self) -> u32 {
        match self.shape {
            Shape::Scalar => 1,
            Shape::Vector(count) => u32::from(count),
            Shape::Matrix { vectors, length } => u32::from(vectors) * u32::from(length),
        }
    }

    /// The same arrangement of other numbers.
    pub fn with(self, of: Scalar) -> Self {
        Self { of, ..self }
    }

    pub(crate) fn is_matrix(self) -> bool {
        matches!(self.shape, Shape::Matrix { .. })
    }
}

/// How many directions an image has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImageDimension {
    One,
    Two,
    Three,
    Cube,
    /// Two, read by whole texels.
    Rectangle,
    Buffer,
}

/// A texture, a storage image, or a texture with its sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImageType {
    /// What its texels are read as.
    pub of: Scalar,
    pub components: u8,
    pub dimension: ImageDimension,
    pub is_arrayed: bool,
    pub is_multisampled: bool,
    pub is_storage: bool,
    /// A read compares with it.
    pub is_shadow: bool,
    pub has_sampler: bool,
    /// The number of its texel format, 0 for one the binding says.
    pub format: u32,
}

impl ImageType {
    /// The coordinates of a texel, its layer not among them.
    pub(crate) fn directions(self) -> u32 {
        match self.dimension {
            ImageDimension::One | ImageDimension::Buffer => 1,
            ImageDimension::Two | ImageDimension::Rectangle => 2,
            ImageDimension::Three | ImageDimension::Cube => 3,
        }
    }

    /// The coordinates of a read with its layer.
    pub(crate) fn coordinates(self) -> u32 {
        self.directions() + u32::from(self.is_arrayed)
    }

    /// The numbers of its size: a cube's faces are square.
    pub(crate) fn sizes(self) -> u32 {
        match self.dimension {
            ImageDimension::Cube => 2 + u32::from(self.is_arrayed),
            _ => self.coordinates(),
        }
    }
}

/// How HLSL's buffers are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferKind {
    Raw,
    Structured,
    /// `AppendStructuredBuffer`.
    Append,
    /// `ConsumeStructuredBuffer`.
    Consume,
    /// `ConstantBuffer<T>`.
    Constants,
    /// `TextureBuffer<T>`.
    Texture,
}

/// A buffer HLSL names as an object.
#[derive(Debug, Clone, PartialEq)]
pub struct BufferType {
    pub kind: BufferKind,
    pub element: Type,
    pub is_writable: bool,
    /// The rows of its matrices lie one after another.
    pub by_rows: bool,
}

/// What a geometry shader's stream makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Points,
    Lines,
    Triangles,
}

/// A type.
#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Void,
    Numeric(Numeric),
    /// `None` for a length that isn't said.
    Array(Rc<Type>, Option<u32>),
    Struct(Rc<Struct>),
    Image(ImageType),
    Sampler {
        compares: bool,
    },
    Buffer(Rc<BufferType>),
    Stream(StreamKind, Rc<Type>),
    /// GLSL's `atomic_uint`.
    Counter,
    /// A name of a function a uniform picks: GLSL's subroutines.
    Subroutine(Name),
    Text,
}

/// A named group of values.
#[derive(Debug, Clone)]
pub struct Struct {
    /// Different for each struct of a program.
    pub(crate) number: u32,
    pub name: Rc<str>,
    pub members: Vec<Member>,
    pub(crate) methods: Vec<Rc<FunctionSyntax>>,
}

impl PartialEq for Struct {
    fn eq(&self, other: &Self) -> bool {
        self.number == other.number
    }
}

/// One value of a struct.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub name: Rc<str>,
    pub of: Type,
    pub(crate) marks: Marks,
}

/// What a declaration says beside its type, computed.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Marks {
    pub words: Vec<Name>,
    pub layout: Vec<(Name, Option<u32>)>,
    pub semantic: Option<Semantic>,
    /// The byte `packoffset` puts it at.
    pub offset: Option<u32>,
}

impl Marks {
    pub fn has(&self, word: &str) -> bool {
        self.words.iter().any(|found| &**found == word)
    }

    /// Whether `layout` has the word.
    pub fn says(&self, word: &str) -> bool {
        self.layout.iter().any(|(found, _)| &**found == word)
    }

    pub fn number(&self, word: &str) -> Option<u32> {
        self.layout
            .iter()
            .rev()
            .find(|(found, _)| &**found == word)
            .and_then(|&(_, number)| number)
    }

    /// Whether matrices lie as the layout or the words say: `true` by rows.
    pub fn by_rows(&self) -> Option<bool> {
        let says = |word: &str| self.has(word) || self.says(word);
        match (says("row_major"), says("column_major")) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        }
    }
}

/// How values are laid out in a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    Std140,
    Std430,
    /// Each part follows the one before at a multiple of its largest number.
    Tight,
    /// Direct3D's constant buffers: registers of 16 bytes that no vector crosses.
    Constants,
    /// Direct3D 9's constants: a register of four floats for each vector, all numbers floats.
    Registers,
}

/// How values are laid out, matrices too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Layout {
    pub rule: Rule,
    /// The numbers of a matrix's vectors lie among each other: GLSL's `row_major`, and HLSL's
    /// `column_major`.
    pub is_interleaved: bool,
}

/// The room a value takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    pub bytes: u32,
    pub alignment: u32,
}

const REGISTER: u32 = 16;

fn up_to(value: u32, alignment: u32) -> u32 {
    value
        .checked_next_multiple_of(alignment.max(1))
        .unwrap_or(u32::MAX)
}

impl Layout {
    /// The vectors of a matrix as they lie in memory: how many, and their length.
    pub(crate) fn stored(self, vectors: u8, length: u8) -> (u32, u32) {
        match self.is_interleaved {
            true => (length.into(), vectors.into()),
            false => (vectors.into(), length.into()),
        }
    }

    fn vector(self, of: Scalar, count: u32) -> Extent {
        let bytes = of.bytes();
        let alignment = match (self.rule, count) {
            (Rule::Registers, _) => REGISTER,
            (Rule::Tight | Rule::Constants, _) | (_, 1) => bytes,
            (_, 2) => 2 * bytes,
            _ => 4 * bytes,
        };
        Extent {
            bytes: bytes * count,
            alignment,
        }
    }

    /// The bytes from one of a matrix's stored vectors to the next.
    pub(crate) fn matrix_stride(self, of: Scalar, stored_length: u32) -> u32 {
        let vector = self.vector(of, stored_length);
        match self.rule {
            Rule::Tight => vector.bytes,
            Rule::Std430 => up_to(vector.bytes, vector.alignment),
            _ => up_to(vector.bytes, vector.alignment.max(REGISTER)),
        }
    }

    /// The bytes from one element of an array to the next.
    pub fn stride(self, element: &Type) -> u32 {
        let extent = self.extent(element);
        match self.rule {
            Rule::Tight | Rule::Std430 => up_to(extent.bytes, extent.alignment),
            _ => up_to(extent.bytes, extent.alignment.max(REGISTER)),
        }
    }

    /// The room `of` takes; an array of unknown length takes none.
    pub fn extent(self, of: &Type) -> Extent {
        match of {
            Type::Numeric(Numeric { of, shape }) => match *shape {
                Shape::Scalar => self.vector(*of, 1),
                Shape::Vector(count) => self.vector(*of, count.into()),
                Shape::Matrix { vectors, length } => {
                    let (count, length) = self.stored(vectors, length);
                    let vector = self.vector(*of, length);
                    let stride = self.matrix_stride(*of, length);
                    self.repeated(vector, stride, count)
                }
            },
            Type::Array(element, length) => {
                let extent = self.extent(element);
                self.repeated(extent, self.stride(element), length.unwrap_or(0))
            }
            Type::Struct(of) => {
                let mut end = 0;
                let mut alignment = 1;
                for (member, offset) in of.members.iter().zip(self.offsets(of)) {
                    let extent = self.of(member).extent(&member.of);
                    end = end.max(offset.saturating_add(extent.bytes));
                    alignment = alignment.max(extent.alignment);
                }
                if matches!(self.rule, Rule::Std140 | Rule::Constants | Rule::Registers) {
                    alignment = alignment.max(REGISTER);
                }
                Extent {
                    bytes: match self.rule {
                        Rule::Constants | Rule::Registers => end,
                        _ => up_to(end, alignment),
                    },
                    alignment,
                }
            }
            _ => Extent {
                bytes: 0,
                alignment: 1,
            },
        }
    }

    fn repeated(self, element: Extent, stride: u32, count: u32) -> Extent {
        let bytes = match self.rule {
            Rule::Constants | Rule::Registers if count > 0 => stride
                .saturating_mul(count - 1)
                .saturating_add(element.bytes),
            _ => stride.saturating_mul(count),
        };
        let alignment = match self.rule {
            Rule::Tight | Rule::Std430 => element.alignment,
            _ => element.alignment.max(REGISTER),
        };
        Extent { bytes, alignment }
    }

    /// This layout with what `member` says about its matrices.
    pub(crate) fn of(self, member: &Member) -> Self {
        self.marked(&member.marks)
    }

    pub(crate) fn marked(self, marks: &Marks) -> Self {
        let is_interleaved = match (marks.by_rows(), self.rule) {
            (None, _) => self.is_interleaved,
            (Some(by_rows), Rule::Std140 | Rule::Std430) => by_rows,
            (Some(by_rows), _) => !by_rows,
        };
        Self {
            is_interleaved,
            ..self
        }
    }

    /// Where a value of type `of` goes when everything up to `end` is taken.
    pub(crate) fn place(self, of: &Type, end: u32) -> u32 {
        let extent = self.extent(of);
        let start = up_to(end, extent.alignment);
        let is_vector = matches!(of, Type::Numeric(numeric) if !numeric.is_matrix());
        let crosses = is_vector && start % REGISTER + extent.bytes > REGISTER;
        match self.rule == Rule::Constants && crosses {
            true => up_to(start, REGISTER),
            false => start,
        }
    }

    /// Where each member of `of` starts.
    pub fn offsets(self, of: &Struct) -> Vec<u32> {
        let mut end = 0;
        of.members
            .iter()
            .map(|member| {
                let own = self.of(member);
                let start = match (member.marks.offset, member.marks.number("offset")) {
                    (Some(offset), _) | (None, Some(offset)) => offset,
                    _ => {
                        let start = own.place(&member.of, end);
                        up_to(start, member.marks.number("align").unwrap_or(1))
                    }
                };
                end = start.saturating_add(own.extent(&member.of).bytes);
                start
            })
            .collect()
    }
}

impl Type {
    /// One number.
    pub fn scalar(of: Scalar) -> Self {
        Self::vector(of, 1)
    }

    /// A vector of `count` numbers, or a scalar for one.
    pub fn vector(of: Scalar, count: u32) -> Self {
        Self::Numeric(Numeric::vector(of, count))
    }

    /// A matrix of `vectors` of `length` numbers.
    pub fn matrix(of: Scalar, vectors: u8, length: u8) -> Self {
        let shape = Shape::Matrix { vectors, length };
        Self::Numeric(Numeric { of, shape })
    }

    /// `length` values of type `of`.
    pub fn array(of: Self, length: Option<u32>) -> Self {
        Self::Array(Rc::new(of), length)
    }

    /// The scalar, vector or matrix it is.
    pub fn numeric(&self) -> Option<Numeric> {
        match self {
            Self::Numeric(numeric) => Some(*numeric),
            _ => None,
        }
    }

    /// The type inside the arrays around it.
    pub fn innermost(&self) -> &Self {
        let mut inner = self;
        while let Self::Array(element, _) = inner {
            inner = element;
        }
        inner
    }

    /// The same arrays around another type.
    pub(crate) fn around(&self, inner: Self) -> Self {
        match self {
            Self::Array(element, length) => Self::array(element.around(inner), *length),
            _ => inner,
        }
    }

    /// How many numbers a value has; `None` when some part of it is none.
    pub fn count(&self) -> Option<u32> {
        match self {
            Self::Numeric(numeric) => Some(numeric.count()),
            Self::Array(element, length) => element.count()?.checked_mul((*length)?),
            Self::Struct(of) => of
                .members
                .iter()
                .try_fold(0u32, |sum, member| sum.checked_add(member.of.count()?)),
            _ => None,
        }
    }

    /// What each of its numbers is, in order.
    pub(crate) fn scalars(&self) -> Vec<Scalar> {
        let mut scalars = Vec::new();
        self.add_scalars(&mut scalars);
        scalars
    }

    fn add_scalars(&self, scalars: &mut Vec<Scalar>) {
        match self {
            Self::Numeric(numeric) => {
                scalars.extend(core::iter::repeat_n(numeric.of, numeric.count() as usize));
            }
            Self::Array(element, length) => {
                for _ in 0..length.unwrap_or(0) {
                    element.add_scalars(scalars);
                }
            }
            Self::Struct(of) => {
                for member in &of.members {
                    member.of.add_scalars(scalars);
                }
            }
            _ => {}
        }
    }

    /// Whether some part of it is a resource and not a value.
    pub(crate) fn has_objects(&self) -> bool {
        match self.innermost() {
            Self::Struct(of) => of.members.iter().any(|member| member.of.has_objects()),
            Self::Void | Self::Numeric(_) | Self::Array(..) | Self::Text | Self::Subroutine(_) => {
                false
            }
            _ => true,
        }
    }

    pub(crate) fn has(&self, wanted: &dyn Fn(Scalar) -> bool) -> bool {
        match self.innermost() {
            Self::Numeric(numeric) => wanted(numeric.of),
            Self::Struct(of) => of.members.iter().any(|member| member.of.has(wanted)),
            _ => false,
        }
    }

    /// Whether the two are the same, a struct with the same name and members too.
    pub(crate) fn is_like(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Struct(a), Self::Struct(b)) => {
                a == b
                    || a.name == b.name
                        && a.members.len() == b.members.len()
                        && a.members
                            .iter()
                            .zip(&b.members)
                            .all(|(a, b)| a.name == b.name && a.of.is_like(&b.of))
            }
            (Self::Array(a, x), Self::Array(b, y)) => {
                (x == y || x.is_none() || y.is_none()) && a.is_like(b)
            }
            (Self::Sampler { .. }, Self::Sampler { .. }) => true,
            (Self::Image(a), Self::Image(b)) => {
                ImageType { format: 0, ..*a } == ImageType { format: 0, ..*b }
            }
            _ => self == other,
        }
    }

    /// The type as an error message calls it.
    pub(crate) fn said(&self) -> alloc::string::String {
        let scalar = |of: Scalar| match of {
            Scalar::Bool => "bool",
            Scalar::Int8 => "int8",
            Scalar::Uint8 => "uint8",
            Scalar::Int16 => "int16",
            Scalar::Uint16 => "uint16",
            Scalar::Int => "int",
            Scalar::Uint => "uint",
            Scalar::Int64 => "int64",
            Scalar::Uint64 => "uint64",
            Scalar::Half => "half",
            Scalar::Float => "float",
            Scalar::Double => "double",
        };
        match self {
            Self::Void => "void".into(),
            Self::Numeric(Numeric { of, shape }) => match shape {
                Shape::Scalar => scalar(*of).into(),
                Shape::Vector(count) => alloc::format!("{}{count}", scalar(*of)),
                Shape::Matrix { vectors, length } => {
                    alloc::format!("{}{vectors}x{length}", scalar(*of))
                }
            },
            Self::Array(element, Some(length)) => alloc::format!("{}[{length}]", element.said()),
            Self::Array(element, None) => alloc::format!("{}[]", element.said()),
            Self::Struct(of) => (&*of.name).into(),
            Self::Image(_) => "texture".into(),
            Self::Sampler { .. } => "sampler".into(),
            Self::Buffer(_) => "buffer".into(),
            Self::Stream(..) => "stream".into(),
            Self::Counter => "atomic counter".into(),
            Self::Subroutine(name) => (&**name).into(),
            Self::Text => "string".into(),
        }
    }
}
