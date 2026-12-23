//! Reads of textures, as both languages ask for them.

use super::assemble::Id;
use super::compile::Compiler;
use super::types::{ImageDimension, ImageType, Member, Numeric, Scalar, Type};
use super::value::Operand;
use super::{Place, Result, fault};
use alloc::rc::Rc;
use alloc::vec::Vec;

/// What a read of a texture gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadKind {
    /// What a filter makes of the texels around a place.
    Filter,
    /// The texel at whole coordinates.
    Fetch,
    /// One number of each of the four texels around a place.
    Gather(u32),
}

/// One read of a texture.
#[derive(Debug, Clone)]
pub(crate) struct Read {
    /// The loaded image, with its sampler unless it is fetched from.
    pub image: Id,
    pub of: ImageType,
    pub kind: ReadKind,
    /// As many as the image has, floats unless it is fetched from.
    pub coordinates: Operand,
    pub compare: Option<Operand>,
    pub bias: Option<Operand>,
    pub level: Option<Operand>,
    pub gradient: Option<(Operand, Operand)>,
    pub offset: Option<Operand>,
    /// Four offsets of two, one for each texel of a gather.
    pub offsets: Option<Operand>,
    pub sample: Option<Operand>,
    pub least_level: Option<Operand>,
    /// Whether the texels are there is asked for too.
    pub is_sparse: bool,
}

const SPARSE_AFTER: u16 = 218;

/// Takes a function's arguments one after another.
pub(crate) struct Arguments<'b> {
    pub left: core::slice::Iter<'b, Operand>,
    pub place: Place,
}

impl<'b> Arguments<'b> {
    pub fn next(&mut self) -> Result<&'b Operand> {
        match self.left.next() {
            Some(argument) => Ok(argument),
            None => fault(self.place, "too few arguments for a texture function"),
        }
    }

    pub fn take(&mut self, compiler: &mut Compiler<'_>, of: Scalar, count: u32) -> Result<Operand> {
        let argument = self.next()?;
        compiler.taken(argument, of, count, self.place)
    }

    pub fn has_more(&self) -> bool {
        self.left.len() > 0
    }

    pub fn end(&self) -> Result<()> {
        match self.has_more() {
            true => fault(self.place, "too many arguments for a texture function"),
            false => Ok(()),
        }
    }
}

impl Read {
    pub fn new(image: Id, of: ImageType, kind: ReadKind, coordinates: Operand) -> Self {
        Self {
            image,
            of,
            kind,
            coordinates,
            compare: None,
            bias: None,
            level: None,
            gradient: None,
            offset: None,
            offsets: None,
            sample: None,
            least_level: None,
            is_sparse: false,
        }
    }

    fn opcode(&self) -> u16 {
        let is_explicit = self.level.is_some() || self.gradient.is_some();
        match (self.kind, self.compare.is_some(), is_explicit) {
            (ReadKind::Fetch, ..) => 95,
            (ReadKind::Gather(_), false, _) => 96,
            (ReadKind::Gather(_), true, _) => 97,
            (ReadKind::Filter, false, false) => 87,
            (ReadKind::Filter, false, true) => 88,
            (ReadKind::Filter, true, false) => 89,
            (ReadKind::Filter, true, true) => 90,
        }
    }
}

impl Compiler<'_> {
    /// The size of a loaded image's level, in floats: what whole texels are divided by.
    fn texels_across(&mut self, image: Id) -> Operand {
        let zero = self.module.number(0);
        let size = self.emitted(103, Type::vector(Scalar::Int, 2), &[image, zero]);
        self.recast(&size, Scalar::Float)
    }

    /// Places on a rectangle count whole texels, and our images are read by parts of one.
    fn read_by_parts(&mut self, read: &Read) -> Read {
        let mut read = read.clone();
        let is_whole =
            read.of.dimension == ImageDimension::Rectangle && read.kind != ReadKind::Fetch;
        if is_whole {
            let size = self.texels_across(read.image);
            let of = Numeric::vector(Scalar::Float, 2);
            let divide = |compiler: &mut Self, value: &Operand| {
                compiler.operate(super::value::code::FLOAT_DIVIDE, of, &[value, &size])
            };
            read.coordinates = divide(self, &read.coordinates);
            if let Some((across, down)) = &read.gradient {
                read.gradient = Some((divide(self, across), divide(self, down)));
            }
            if read.kind == ReadKind::Filter && read.gradient.is_none() && read.level.is_none() {
                read.bias = None;
                read.level = Some(self.float(0.0));
            }
        }
        read
    }

    /// The texel, or the one number a comparison gives, and the code that says whether it was
    /// there when that is asked for.
    pub fn read_texture(&mut self, read: &Read) -> (Operand, Option<Operand>) {
        let read = self.read_by_parts(read);
        let is_single = read.compare.is_some() && read.kind == ReadKind::Filter;
        let of = Type::vector(read.of.of, if is_single { 1 } else { 4 });
        let mut operands = alloc::vec![read.image, read.coordinates.id()];
        operands.extend(read.compare.as_ref().map(Operand::id));
        if let (ReadKind::Gather(component), None) = (read.kind, &read.compare) {
            operands.push(self.module.number(component));
        }
        let extras = [
            (0x1, &read.bias, None),
            (0x2, &read.level, None),
            (
                0x4,
                &read.gradient.as_ref().map(|(across, _)| across.clone()),
                read.gradient.as_ref().map(|(_, down)| down.id()),
            ),
            (0x10, &read.offset, None),
            (0x20, &read.offsets, None),
            (0x40, &read.sample, None),
            (0x80, &read.least_level, None),
        ];
        let mut mask = 0;
        let mut words: Vec<Id> = Vec::new();
        for (bit, first, second) in extras {
            if let Some(first) = first {
                mask |= bit;
                words.push(first.id());
                words.extend(second);
            }
        }
        if mask != 0 {
            operands.push(mask);
            operands.extend(words);
        }
        let opcode = read.opcode();
        if !read.is_sparse {
            return (self.emitted(opcode, of, &operands), None);
        }
        let code = Type::scalar(Scalar::Int);
        let both = self.pair(code.clone(), of.clone());
        let found = self.emitted(opcode + SPARSE_AFTER, both, &operands);
        let texel = self.extracted(&found, 1, &of);
        (texel, Some(self.extracted(&found, 0, &code)))
    }

    /// A struct of two values, for the instructions that give both.
    pub fn pair(&mut self, first: Type, second: Type) -> Type {
        let member = |name: &str, of: Type| Member {
            name: Rc::from(name),
            of,
            marks: Default::default(),
        };
        let members = alloc::vec![member("first", first), member("second", second)];
        self.new_struct(Rc::from("pair"), members, Vec::new())
    }

    /// The size of a loaded image, of one of its levels when `level` is given.
    pub fn image_size(&mut self, image: Id, of: ImageType, level: Option<&Operand>) -> Operand {
        let result = Type::vector(Scalar::Int, of.sizes());
        match level {
            Some(level) => self.emitted(103, result, &[image, level.id()]),
            None => self.emitted(104, result, &[image]),
        }
    }

    /// The image itself, from the variable or the parameter it is reached through.
    pub fn loaded_image(&mut self, image: &Operand, of: ImageType) -> Id {
        self.emit(super::value::code::LOAD, &Type::Image(of), &[image.id()])
    }

    /// An atomic operation on what `pointer` points to, over the whole device; what was there
    /// before.
    pub fn atomic(&mut self, opcode: u16, of: Scalar, pointer: Id, values: &[Id]) -> Operand {
        let device = self.module.number(1);
        let relaxed = self.module.number(0);
        let mut operands = alloc::vec![pointer, device, relaxed];
        if opcode == 230 {
            operands.push(relaxed);
        }
        operands.extend_from_slice(values);
        self.emitted(opcode, Type::scalar(of), &operands)
    }

    /// The instruction of an atomic operation on numbers of type `of`.
    pub fn atomic_opcode(name: &str, of: Scalar) -> Option<u16> {
        let is_float = of.is_float();
        let is_signed = of.is_signed();
        Some(match name {
            "Add" if is_float => 6035,
            "Min" if is_float => 5614,
            "Max" if is_float => 5615,
            "Exchange" => 229,
            _ if is_float => return None,
            "Add" => 234,
            "Min" if is_signed => 236,
            "Min" => 237,
            "Max" if is_signed => 238,
            "Max" => 239,
            "And" => 240,
            "Or" => 241,
            "Xor" => 242,
            "CompareExchange" => 230,
            _ => return None,
        })
    }

    /// The pointer to a texel, for an atomic operation on it.
    pub fn texel_pointer(&mut self, image: Id, coordinates: Id, sample: Option<Id>) -> Id {
        let sample = match sample {
            Some(sample) => sample,
            None => self.module.number(0),
        };
        let word = self.module.scalar(Scalar::Uint);
        let any = self
            .module
            .pointer(crate::spirv::numbers::class::FUNCTION, word);
        self.emit_as(60, any, &[image, coordinates, sample])
    }
}
