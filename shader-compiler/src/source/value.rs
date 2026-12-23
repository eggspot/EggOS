//! Values and places while a source is compiled: reading, writing, converting and computing
//! them, with everything known at once computed at once.

use super::assemble::{Assembler, Id, put};
use super::compile::Compiler;
use super::tree::Name;
use super::types::{ImageType, Layout, Numeric, Scalar, Shape, Type};
use super::{Dialect, Place, Result, fault};
use crate::fold;
use crate::ir::Alu;
use crate::spirv::arithmetic::{conversion, plain_function, simple};
use crate::spirv::numbers::class;
use alloc::rc::Rc;
use alloc::vec::Vec;

/// The most numbers a value converted number by number may have.
const MOST_SCALARS: u32 = 1 << 14;

/// The numbers of what is used most of SPIR-V.
pub(crate) mod code {
    pub const FUNCTION_CALL: u16 = 57;
    pub const LOAD: u16 = 61;
    pub const STORE: u16 = 62;
    pub const ACCESS_CHAIN: u16 = 65;
    pub const VECTOR_EXTRACT_DYNAMIC: u16 = 77;
    pub const VECTOR_SHUFFLE: u16 = 79;
    pub const CONSTRUCT: u16 = 80;
    pub const EXTENDED: u16 = 12;
    pub const NEGATE: u16 = 126;
    pub const FLOAT_NEGATE: u16 = 127;
    pub const ADD: u16 = 128;
    pub const FLOAT_ADD: u16 = 129;
    pub const SUBTRACT: u16 = 130;
    pub const FLOAT_SUBTRACT: u16 = 131;
    pub const MULTIPLY: u16 = 132;
    pub const FLOAT_MULTIPLY: u16 = 133;
    pub const UNSIGNED_DIVIDE: u16 = 134;
    pub const SIGNED_DIVIDE: u16 = 135;
    pub const FLOAT_DIVIDE: u16 = 136;
    pub const DOT: u16 = 148;
    pub const ANY: u16 = 154;
    pub const ALL: u16 = 155;
    pub const LOGICAL_EQUAL: u16 = 164;
    pub const LOGICAL_NOT_EQUAL: u16 = 165;
    pub const LOGICAL_OR: u16 = 166;
    pub const LOGICAL_AND: u16 = 167;
    pub const LOGICAL_NOT: u16 = 168;
    pub const SELECT: u16 = 169;
    pub const EQUAL: u16 = 170;
    pub const NOT_EQUAL: u16 = 171;
    pub const FLOAT_EQUAL: u16 = 180;
    pub const FLOAT_NOT_EQUAL: u16 = 183;
    pub const SHIFT_RIGHT: u16 = 194;
    pub const SHIFT_RIGHT_SIGNED: u16 = 195;
    pub const SHIFT_LEFT: u16 = 196;
    pub const BITCAST: u16 = 124;
}

/// The scopes of barriers and atomic operations, and what a barrier orders, with "acquire and
/// release" in it.
pub(crate) mod order {
    pub const DEVICE: u32 = 1;
    pub const WORKGROUP: u32 = 2;
    pub const SUBGROUP: u32 = 3;
    pub const BUFFERS: u32 = 0x48;
    pub const SHARED: u32 = 0x108;
    pub const IMAGES: u32 = 0x808;
    pub const OUTPUTS: u32 = 0x1008;
    pub const ALL_MEMORY: u32 = BUFFERS | SHARED | IMAGES;
}

/// A value, or something that is read and written.
#[derive(Debug, Clone)]
pub(crate) struct Operand {
    pub of: Type,
    pub held: Held,
}

#[derive(Debug, Clone)]
pub(crate) enum Held {
    /// A value, with its numbers' bits when they are known.
    Value(Id, Option<Rc<[u64]>>),
    Place(Pointer),
    Texel(Rc<Texel>),
    /// Each member of a struct on its own, because some are resources.
    Parts(Vec<Operand>),
    /// Values in braces that have no type yet.
    List(Vec<Operand>),
    /// An object nothing was given to yet.
    Nothing,
    Text(Name),
}

/// Where a value lies.
#[derive(Debug, Clone)]
pub(crate) struct Pointer {
    pub id: Id,
    /// How it lies there when it is in a buffer.
    pub layout: Option<Layout>,
    /// The numbers picked from what `id` points to, and what that is.
    pub parts: Option<(Rc<[u8]>, Numeric)>,
    /// The bits of all of it when they never change.
    pub known: Option<Rc<[u64]>>,
    pub is_fixed: bool,
}

impl Pointer {
    pub fn new(id: Id) -> Self {
        Self {
            id,
            layout: None,
            parts: None,
            known: None,
            is_fixed: false,
        }
    }
}

/// One texel of a storage image, or one element of a typed buffer.
#[derive(Debug, Clone)]
pub(crate) struct Texel {
    /// The pointer to the image.
    pub image: Id,
    pub of: ImageType,
    pub coordinates: Id,
    pub sample: Option<Id>,
}

impl Operand {
    pub fn place(of: Type, id: Id) -> Self {
        Self {
            of,
            held: Held::Place(Pointer::new(id)),
        }
    }

    pub fn fixed(of: Type, id: Id) -> Self {
        Self {
            of,
            held: Held::Place(Pointer {
                is_fixed: true,
                ..Pointer::new(id)
            }),
        }
    }

    pub fn nothing() -> Self {
        Self {
            of: Type::Void,
            held: Held::Nothing,
        }
    }

    /// The bits of its numbers when they are known.
    pub fn known(&self) -> Option<&Rc<[u64]>> {
        match &self.held {
            Held::Value(_, known) => known.as_ref(),
            Held::Place(Pointer {
                known, parts: None, ..
            }) => known.as_ref(),
            _ => None,
        }
    }

    /// The id of a value; one that means nothing for all else.
    pub fn id(&self) -> Id {
        match &self.held {
            Held::Value(id, _) => *id,
            Held::Place(pointer) => pointer.id,
            _ => 0,
        }
    }

    pub fn numeric(&self) -> Numeric {
        self.of
            .numeric()
            .unwrap_or(Numeric::vector(Scalar::Uint, 1))
    }

    pub fn count(&self) -> u32 {
        self.of.count().unwrap_or(0)
    }

    /// Whether it lies where the program may write.
    pub fn is_writable(&self) -> bool {
        match &self.held {
            Held::Place(pointer) => !pointer.is_fixed && pointer.known.is_none(),
            Held::Parts(parts) => parts.iter().all(Self::is_writable),
            Held::Texel(texel) => texel.of.is_storage,
            _ => false,
        }
    }
}

/// The bits `value` has as a float, or as the integer it is.
pub(crate) fn float_bits(value: f64, of: Scalar) -> u64 {
    fold::float_bits(value, of.width())
}

impl Compiler<'_> {
    /// An instruction with a result of type `of`.
    pub fn emit(&mut self, opcode: u16, of: &Type, operands: &[u32]) -> Id {
        let of = self.module.type_of(of, None);
        self.emit_as(opcode, of, operands)
    }

    pub fn emit_as(&mut self, opcode: u16, of: Id, operands: &[u32]) -> Id {
        let id = self.module.id();
        let all = [&[of, id], operands].concat();
        put(&mut self.code.words, opcode, &all);
        if self.is_exact && matches!(opcode, 12 | 129 | 131 | 133 | 142..=148) {
            self.module
                .decorate(id, crate::spirv::numbers::decoration::NO_CONTRACTION, &[]);
        }
        id
    }

    /// The same as a value.
    pub fn emitted(&mut self, opcode: u16, of: Type, operands: &[u32]) -> Operand {
        let id = self.emit(opcode, &of, operands);
        Operand {
            of,
            held: Held::Value(id, None),
        }
    }

    pub fn effect(&mut self, opcode: u16, operands: &[u32]) {
        put(&mut self.code.words, opcode, operands);
    }

    pub fn constant(&mut self, of: Type, bits: impl Into<Rc<[u64]>>) -> Operand {
        let bits = bits.into();
        let id = self.module.composite(&of, &bits);
        Operand {
            of,
            held: Held::Value(id, Some(bits)),
        }
    }

    pub fn number(&mut self, value: u32) -> Operand {
        self.constant(Type::scalar(Scalar::Uint), [u64::from(value)])
    }

    pub fn integer(&mut self, value: i32) -> Operand {
        self.constant(Type::scalar(Scalar::Int), [u64::from(value as u32)])
    }

    pub fn float(&mut self, value: f64) -> Operand {
        let bits = float_bits(value, Scalar::Float);
        self.constant(Type::scalar(Scalar::Float), [bits])
    }

    pub fn truth(&mut self, value: bool) -> Operand {
        self.constant(Type::scalar(Scalar::Bool), [u64::from(value)])
    }

    /// `of` with every number the one `value` is.
    pub fn repeated(&mut self, of: Numeric, value: f64) -> Operand {
        let bits = match of.of.is_float() {
            true => float_bits(value, of.of),
            false => value as i64 as u64 & of.of.width().mask(),
        };
        self.constant(Type::Numeric(of), alloc::vec![bits; of.count() as usize])
    }

    pub fn zero(&mut self, of: &Type) -> Operand {
        let count = of.count().unwrap_or(1) as usize;
        self.constant(of.clone(), alloc::vec![0; count])
    }

    /// The pointer to a part of what `id` points to.
    pub fn chain(&mut self, id: Id, steps: &[Id]) -> Id {
        let word = self.module.scalar(Scalar::Uint);
        let any = self.module.pointer(class::FUNCTION, word);
        self.emit_as(code::ACCESS_CHAIN, any, &[&[id], steps].concat())
    }

    /// A variable of this function.
    pub fn temporary(&mut self, of: &Type) -> Operand {
        let inner = self.module.type_of(of, None);
        let pointer = self.module.pointer(class::FUNCTION, inner);
        let id = self.module.id();
        put(
            &mut self.code.variables,
            59,
            &[pointer, id, class::FUNCTION],
        );
        Operand::place(of.clone(), id)
    }

    /// The value `operand` is or that lies there now.
    pub fn load(&mut self, operand: &Operand, place: Place) -> Result<Operand> {
        match &operand.held {
            Held::Value(..) => Ok(operand.clone()),
            Held::Place(pointer) => {
                if operand.of.has_objects() {
                    return Ok(operand.clone());
                }
                Ok(self.load_place(&operand.of, pointer))
            }
            Held::Texel(texel) => Ok(self.load_texel(&operand.of, texel)),
            Held::List(_) => fault(place, "values in braces have no type here"),
            Held::Nothing => fault(place, "this has no value"),
            Held::Parts(_) if !operand.of.has_objects() => self.gathered(operand, place),
            Held::Parts(_) | Held::Text(_) => Ok(operand.clone()),
        }
    }

    /// The whole of a struct, or of an array of them, whose members are each on their own.
    fn gathered(&mut self, operand: &Operand, place: Place) -> Result<Operand> {
        let mut values = Vec::new();
        match (&operand.of, &operand.held) {
            (Type::Array(_, Some(length)), _) => {
                for index in 0..*length {
                    let index = self.number(index);
                    let element = self.element(operand, &index, place)?;
                    values.push(self.load(&element, place)?);
                }
            }
            (_, Held::Parts(parts)) => {
                for part in parts {
                    values.push(self.load(part, place)?);
                }
            }
            _ => return fault(place, "this has no value"),
        }
        Ok(self.construct(operand.of.clone(), &values))
    }

    fn load_place(&mut self, of: &Type, pointer: &Pointer) -> Operand {
        if let Some(known) = &pointer.known {
            let bits: Rc<[u64]> = match &pointer.parts {
                Some((parts, _)) => parts
                    .iter()
                    .map(|&part| known.get(usize::from(part)).copied().unwrap_or(0))
                    .collect(),
                None => known.clone(),
            };
            return self.constant(of.clone(), bits);
        }
        match &pointer.parts {
            Some((parts, whole)) if parts.len() == 1 => {
                let id = self.part_place(pointer.id, *whole, parts[0]);
                self.load_whole(of, id, pointer.layout)
            }
            Some((parts, whole)) => {
                let whole = self.load_whole(&Type::Numeric(*whole), pointer.id, pointer.layout);
                self.shuffled(&whole, parts)
            }
            None => self.load_whole(of, pointer.id, pointer.layout),
        }
    }

    /// The pointer to number `part` of a vector or matrix.
    fn part_place(&mut self, id: Id, whole: Numeric, part: u8) -> Id {
        let steps = match whole.shape {
            Shape::Scalar => return id,
            Shape::Vector(_) | Shape::Matrix { length: 1, .. } => alloc::vec![part],
            Shape::Matrix { length, .. } => alloc::vec![part / length, part % length],
        };
        let steps: Vec<Id> = steps
            .into_iter()
            .map(|step| self.module.number(step.into()))
            .collect();
        self.chain(id, &steps)
    }

    fn load_whole(&mut self, of: &Type, id: Id, layout: Option<Layout>) -> Operand {
        let is_stored_so =
            |layout: Layout| !of.has(&|scalar| Assembler::stored_scalar(scalar, layout) != scalar);
        let Some(layout) = layout.filter(|&layout| !is_stored_so(layout)) else {
            return self.emitted(code::LOAD, of.clone(), &[id]);
        };
        let mut parts = Vec::new();
        match of {
            Type::Numeric(numeric) => {
                let stored = numeric.with(Assembler::stored_scalar(numeric.of, layout));
                let raw = self.emitted(code::LOAD, Type::Numeric(stored), &[id]);
                return self.recast(&raw, numeric.of);
            }
            Type::Array(element, length) => {
                for index in 0..length.unwrap_or(0) {
                    let index = self.module.number(index);
                    let part = self.chain(id, &[index]);
                    parts.push(self.load_whole(element, part, Some(layout)));
                }
            }
            Type::Struct(inner) => {
                for (index, member) in (0..).zip(&inner.members) {
                    let index = self.module.number(index);
                    let part = self.chain(id, &[index]);
                    parts.push(self.load_whole(&member.of, part, Some(layout.of(member))));
                }
            }
            _ => {}
        }
        self.construct(of.clone(), &parts)
    }

    fn load_texel(&mut self, of: &Type, texel: &Texel) -> Operand {
        let image = self.emit(code::LOAD, &Type::Image(texel.of), &[texel.image]);
        let four = Type::vector(texel.of.of, 4);
        let mut operands = alloc::vec![image, texel.coordinates];
        if let Some(sample) = texel.sample {
            operands.extend([0x40, sample]);
        }
        let opcode = if texel.of.is_storage { 98 } else { 95 };
        let whole = self.emitted(opcode, four, &operands);
        let parts: Vec<u8> = (0..of.count().unwrap_or(4) as u8).collect();
        self.shuffled(&whole, &parts)
    }

    /// Writes `value`, already of the right type, to `target`.
    pub fn store(&mut self, target: &Operand, value: &Operand, place: Place) -> Result<()> {
        match &target.held {
            Held::Place(Pointer { is_fixed: true, .. }) | Held::Value(..) | Held::Text(_) => {
                fault(place, "this can't be written")
            }
            Held::Place(pointer) => {
                let layout = pointer.layout;
                let Some((parts, whole)) = &pointer.parts else {
                    self.store_whole(pointer.id, value, layout);
                    return Ok(());
                };
                for (index, &part) in (0..).zip(&**parts) {
                    let id = self.part_place(pointer.id, *whole, part);
                    let one = self.part(value, index);
                    self.store_whole(id, &one, layout);
                }
                Ok(())
            }
            Held::Texel(texel) => {
                let mut parts = alloc::vec![value.clone()];
                let of = value.numeric();
                for _ in of.count()..4 {
                    parts.push(self.zero(&Type::scalar(of.of)));
                }
                let four = self.construct(Type::vector(of.of, 4), &parts);
                let image = self.emit(code::LOAD, &Type::Image(texel.of), &[texel.image]);
                self.effect(99, &[image, texel.coordinates, four.id()]);
                Ok(())
            }
            Held::Parts(parts) => {
                if let (Type::Struct(of), Held::Value(..)) = (&target.of, &value.held) {
                    for ((index, member), part) in (0..).zip(&of.members).zip(parts) {
                        let own = self.extracted(value, index, &member.of);
                        self.store(part, &own, place)?;
                    }
                    return Ok(());
                }
                let Held::Parts(values) = &value.held else {
                    return fault(place, "this can't be written");
                };
                for (target, value) in parts.iter().zip(values) {
                    if !target.of.has_objects() {
                        let value = self.load(value, place)?;
                        self.store(target, &value, place)?;
                    }
                }
                Ok(())
            }
            Held::List(_) | Held::Nothing => fault(place, "this can't be written"),
        }
    }

    fn store_whole(&mut self, id: Id, value: &Operand, layout: Option<Layout>) {
        let is_stored_so = |layout: Layout| {
            !value
                .of
                .has(&|scalar| Assembler::stored_scalar(scalar, layout) != scalar)
        };
        let Some(layout) = layout.filter(|&layout| !is_stored_so(layout)) else {
            self.effect(code::STORE, &[id, value.id()]);
            return;
        };
        match value.of.clone() {
            Type::Numeric(numeric) => {
                let stored = Assembler::stored_scalar(numeric.of, layout);
                let raw = self.recast(value, stored);
                self.effect(code::STORE, &[id, raw.id()]);
            }
            Type::Array(element, length) => {
                for index in 0..length.unwrap_or(0) {
                    let part = self.extracted(value, index, &element);
                    let index = self.module.number(index);
                    let inner = self.chain(id, &[index]);
                    self.store_whole(inner, &part, Some(layout));
                }
            }
            Type::Struct(of) => {
                for (index, member) in (0..).zip(&of.members) {
                    let part = self.extracted(value, index, &member.of);
                    let index = self.module.number(index);
                    let inner = self.chain(id, &[index]);
                    self.store_whole(inner, &part, Some(layout.of(member)));
                }
            }
            _ => {}
        }
    }

    /// Part `index` of a value of a composite type; the part's type is `of`.
    pub fn extracted(&mut self, value: &Operand, index: u32, of: &Type) -> Operand {
        if let Some(known) = value.known() {
            let first = match &value.of {
                Type::Struct(whole) => whole.members[..index as usize]
                    .iter()
                    .map(|member| member.of.count().unwrap_or(0))
                    .sum(),
                _ => index * of.count().unwrap_or(1),
            } as usize;
            let count = of.count().unwrap_or(0) as usize;
            if let Some(bits) = known.get(first..first + count) {
                let bits: Rc<[u64]> = Rc::from(bits);
                return self.constant(of.clone(), bits);
            }
        }
        self.emitted(81, of.clone(), &[value.id(), index])
    }

    /// The numbers `parts` of a value, counted through all of it.
    pub fn shuffled(&mut self, value: &Operand, parts: &[u8]) -> Operand {
        let of = Type::vector(value.numeric().of, crate::ir::number(parts.len()));
        if let Some(known) = value.known() {
            let bits: Rc<[u64]> = parts
                .iter()
                .map(|&part| known.get(usize::from(part)).copied().unwrap_or(0))
                .collect();
            return self.constant(of, bits);
        }
        let is_whole = value.of == of
            && parts
                .iter()
                .enumerate()
                .all(|(at, &part)| at == part.into());
        if is_whole {
            return value.clone();
        }
        let id = value.id();
        let mut operands = alloc::vec![id, id];
        operands.extend(parts.iter().map(|&part| u32::from(part)));
        self.emitted(code::VECTOR_SHUFFLE, of, &operands)
    }

    /// Number `index` of a value of any type, counted through all of it.
    pub fn part(&mut self, value: &Operand, index: u32) -> Operand {
        let of = match &value.of {
            Type::Numeric(numeric) => numeric.of,
            other => other
                .scalars()
                .get(index as usize)
                .copied()
                .unwrap_or(Scalar::Uint),
        };
        self.part_of(value, index, of)
    }

    fn part_of(&mut self, value: &Operand, index: u32, of: Scalar) -> Operand {
        if value.count() == 1 && matches!(value.of, Type::Numeric(_)) {
            return value.clone();
        }
        let known = value
            .known()
            .and_then(|known| known.get(index as usize))
            .copied();
        match known {
            Some(bits) => self.constant(Type::scalar(of), [bits]),
            None => {
                let id = value.id();
                self.emitted(code::VECTOR_SHUFFLE, Type::scalar(of), &[id, id, index])
            }
        }
    }

    /// A value of type `of` made of `parts`, whose numbers are its own in order.
    pub fn construct(&mut self, of: Type, parts: &[Operand]) -> Operand {
        if let [one] = parts
            && one.of == of
        {
            return one.clone();
        }
        let known: Option<Vec<&Rc<[u64]>>> = parts.iter().map(Operand::known).collect();
        if let Some(known) = known {
            let bits: Rc<[u64]> = known.iter().flat_map(|bits| bits.iter().copied()).collect();
            return self.constant(of, bits);
        }
        let ids: Vec<Id> = parts.iter().map(Operand::id).collect();
        self.emitted(code::CONSTRUCT, of, &ids)
    }

    /// `value` as many times as `of` has numbers, when it is a single one.
    pub fn spread(&mut self, value: &Operand, of: Numeric) -> Operand {
        let count = of.count();
        if value.count() == count && value.numeric().shape == of.shape {
            return value.clone();
        }
        let result = Type::Numeric(of.with(value.numeric().of));
        let parts = alloc::vec![value.clone(); (count / value.count().max(1)) as usize];
        self.construct(result, &parts)
    }

    /// An instruction that computes each number of `of` from the arguments' in its place.
    pub fn operate(&mut self, opcode: u16, of: Numeric, arguments: &[&Operand]) -> Operand {
        if let Some(bits) = folded(opcode, of, arguments) {
            return self.constant(Type::Numeric(of), bits);
        }
        let ids: Vec<Id> = arguments.iter().map(|argument| argument.id()).collect();
        self.emitted(opcode, Type::Numeric(of), &ids)
    }

    /// Function `number` of GLSL's extended set.
    pub fn extended(&mut self, number: u32, of: Type, arguments: &[&Operand]) -> Operand {
        if let (Some(alu), Some(numeric)) = (plain_function(number), of.numeric())
            && let Some(bits) = fold_each(alu, numeric, arguments, false, false)
        {
            return self.constant(of, bits);
        }
        let mut operands = alloc::vec![self.module.functions_set, number];
        operands.extend(arguments.iter().map(|argument| argument.id()));
        self.emitted(code::EXTENDED, of, &operands)
    }

    /// The numbers of `value` as numbers of another kind.
    pub fn recast(&mut self, value: &Operand, to: Scalar) -> Operand {
        let numeric = value.numeric();
        let from = numeric.of;
        let of = numeric.with(to);
        if from == to {
            return value.clone();
        }
        if to == Scalar::Bool {
            let zero = self.repeated(numeric, 0.0);
            let opcode = match from.is_float() {
                true => code::FLOAT_NOT_EQUAL,
                false => code::NOT_EQUAL,
            };
            return self.operate(opcode, of, &[value, &zero]);
        }
        if from == Scalar::Bool {
            let one = self.repeated(of, 1.0);
            let zero = self.repeated(of, 0.0);
            return self.operate(code::SELECT, of, &[value, &one, &zero]);
        }
        let opcode = match (from.is_float(), to.is_float()) {
            (true, true) => 115,
            (true, false) if to.is_signed() => 110,
            (true, false) => 109,
            (false, true) if from.is_signed() => 111,
            (false, true) => 112,
            (false, false) if from.width() == to.width() => {
                return Operand {
                    of: Type::Numeric(of),
                    held: value.held.clone(),
                };
            }
            (false, false) if from.is_signed() => 114,
            (false, false) => 113,
        };
        self.operate(opcode, of, &[value])
    }

    /// The same bits as numbers of type `of`.
    pub fn bitcast(&mut self, value: &Operand, of: Type) -> Operand {
        let same_width = value.numeric().of.width()
            == of.numeric().map_or(value.numeric().of, |of| of.of).width();
        match (value.known(), same_width) {
            (Some(bits), true) => {
                let bits = bits.clone();
                self.constant(of, bits)
            }
            _ => self.emitted(code::BITCAST, of, &[value.id()]),
        }
    }

    /// `value` as type `to` the way the language does it by itself.
    pub fn convert(&mut self, value: &Operand, to: &Type, place: Place) -> Result<Operand> {
        if let Held::List(parts) = &value.held {
            return self.listed(parts, to, place);
        }
        if value.of == *to {
            return self.load(value, place);
        }
        if to.has_objects() {
            return match value.of.is_like(to) {
                true => Ok(value.clone()),
                false => self.mismatch(&value.of, to, place),
            };
        }
        if matches!(value.held, Held::Text(_)) || distance(self.dialect, &value.of, to).is_none() {
            return self.mismatch(&value.of, to, place);
        }
        self.cast(value, to, place)
    }

    fn mismatch<T>(&self, from: &Type, to: &Type, place: Place) -> Result<T> {
        fault(
            place,
            alloc::format!("cannot convert from '{}' to '{}'", from.said(), to.said()),
        )
    }

    /// `value` as type `to`, asked for by the program.
    pub fn cast(&mut self, value: &Operand, to: &Type, place: Place) -> Result<Operand> {
        if let Held::List(parts) = &value.held {
            return self.listed(parts, to, place);
        }
        let value = self.load(value, place)?;
        if value.of == *to {
            return Ok(value);
        }
        if value.of.is_like(to) {
            return Ok(Operand {
                of: to.clone(),
                ..value
            });
        }
        let (Some(count), Some(wanted)) = (value.of.count(), to.count()) else {
            return self.mismatch(&value.of, to, place);
        };
        if let (Some(from), Some(numeric)) = (value.of.numeric(), to.numeric()) {
            let value = match (from.shape, numeric.shape) {
                _ if from.shape == numeric.shape => value,
                (Shape::Scalar, _) => self.spread(&value, numeric),
                (_, Shape::Scalar) => self.part(&value, 0),
                (Shape::Vector(given), Shape::Vector(count)) if given >= count => {
                    let parts: Vec<u8> = (0..count).collect();
                    self.shuffled(&value, &parts)
                }
                (
                    Shape::Matrix {
                        vectors: from_vectors,
                        length: from_length,
                    },
                    Shape::Matrix { vectors, length },
                ) if vectors <= from_vectors && length <= from_length => {
                    let parts: Vec<u8> = (0..vectors)
                        .flat_map(|vector| {
                            (0..length).map(move |place| vector * from_length + place)
                        })
                        .collect();
                    self.arranged(&value, &parts, numeric)
                }
                _ if count == wanted => {
                    let parts: Vec<u8> = (0..count as u8).collect();
                    self.arranged(&value, &parts, numeric)
                }
                _ => return self.mismatch(&value.of, to, place),
            };
            return Ok(self.recast(&value, numeric.of));
        }
        let is_single = count == 1;
        if !is_single && count < wanted || wanted > MOST_SCALARS {
            return self.mismatch(&value.of, to, place);
        }
        let (from, scalars) = (value.of.scalars(), to.scalars());
        let mut parts = Vec::with_capacity(scalars.len());
        for (index, &scalar) in (0..).zip(&scalars) {
            let index = if is_single { 0 } else { index };
            let part = self.part_of(&value, index, from[index as usize]);
            parts.push(self.recast(&part, scalar));
        }
        Ok(self.construct(to.clone(), &parts))
    }

    /// The numbers `parts` of a value as a vector or matrix like `of`.
    pub fn arranged(&mut self, value: &Operand, parts: &[u8], of: Numeric) -> Operand {
        let result = Type::Numeric(of.with(value.numeric().of));
        if let Some(known) = value.known() {
            let bits: Rc<[u64]> = parts
                .iter()
                .map(|&part| known.get(usize::from(part)).copied().unwrap_or(0))
                .collect();
            return self.constant(result, bits);
        }
        let id = value.id();
        let mut operands = alloc::vec![id, id];
        operands.extend(parts.iter().map(|&part| u32::from(part)));
        match of.is_matrix() {
            false => self.emitted(code::VECTOR_SHUFFLE, result, &operands),
            true => {
                let singles: Vec<Operand> = parts
                    .iter()
                    .map(|&part| self.part(value, part.into()))
                    .collect();
                self.construct(result, &singles)
            }
        }
    }

    /// A value of type `to` from the values in braces.
    fn listed(&mut self, parts: &[Operand], to: &Type, place: Place) -> Result<Operand> {
        let fits_parts = match to {
            Type::Array(_, Some(length)) => parts.len() == *length as usize,
            Type::Struct(of) => parts.len() == of.members.len(),
            _ => false,
        };
        if fits_parts {
            let mut converted = Vec::with_capacity(parts.len());
            for (index, part) in parts.iter().enumerate() {
                let of = match to {
                    Type::Struct(of) => &of.members[index].of,
                    Type::Array(element, _) => element,
                    _ => to,
                };
                let is_whole = matches!(part.held, Held::List(_))
                    || distance(self.dialect, &part.of, of).is_some();
                if !is_whole {
                    converted.clear();
                    break;
                }
                converted.push(self.convert(part, of, place)?);
            }
            if converted.len() == parts.len() {
                return Ok(match to.has_objects() {
                    true => Operand {
                        of: to.clone(),
                        held: Held::Parts(converted),
                    },
                    false => self.construct(to.clone(), &converted),
                });
            }
        }
        let mut singles = Vec::new();
        self.flatten(parts, &mut singles, place)?;
        let scalars = to.scalars();
        if singles.len() != scalars.len() {
            let text = alloc::format!(
                "{} values in braces where '{}' has {}",
                singles.len(),
                to.said(),
                scalars.len()
            );
            return fault(place, text);
        }
        for (single, &scalar) in singles.iter_mut().zip(&scalars) {
            *single = self.recast(single, scalar);
        }
        Ok(self.construct(to.clone(), &singles))
    }

    fn flatten(
        &mut self,
        parts: &[Operand],
        singles: &mut Vec<Operand>,
        place: Place,
    ) -> Result<()> {
        for part in parts {
            if let Held::List(inner) = &part.held {
                self.flatten(inner, singles, place)?;
                continue;
            }
            let value = self.load(part, place)?;
            let Some(count) = value.of.count().filter(|&count| count <= MOST_SCALARS) else {
                return fault(place, "this can't stand in braces");
            };
            for index in 0..count {
                singles.push(self.part(&value, index));
            }
        }
        Ok(())
    }

    /// The values of a function's arguments.
    pub fn loaded(&mut self, arguments: &[Operand], place: Place) -> Result<Vec<Operand>> {
        arguments
            .iter()
            .map(|argument| self.load(argument, place))
            .collect()
    }

    /// `value` as `count` numbers of type `of`, the way an argument is converted.
    pub fn taken(
        &mut self,
        value: &Operand,
        of: Scalar,
        count: u32,
        place: Place,
    ) -> Result<Operand> {
        self.convert(value, &Type::vector(of, count), place)
    }

    /// Hands `value` to an argument the function writes.
    pub fn hand_out(&mut self, target: &Operand, value: &Operand, place: Place) -> Result<()> {
        let value = self.convert(value, &target.of, place)?;
        self.store(target, &value, place)
    }

    /// The pointer to what `operand` is, as an instruction needs it.
    pub fn pointer_to(&mut self, operand: &Operand, place: Place) -> Result<Id> {
        match &operand.held {
            Held::Place(Pointer {
                id,
                parts: Some((parts, whole)),
                ..
            }) if parts.len() == 1 => Ok(self.part_place(*id, *whole, parts[0])),
            Held::Place(Pointer {
                id, parts: None, ..
            }) => Ok(*id),
            _ => fault(place, "this needs a variable"),
        }
    }
}

/// How far a conversion the language does by itself goes; `None` when it does none.
pub(crate) fn distance(dialect: Dialect, from: &Type, to: &Type) -> Option<u32> {
    if from == to {
        return Some(0);
    }
    if from.is_like(to) {
        return Some(1);
    }
    let (Some(a), Some(b)) = (from.numeric(), to.numeric()) else {
        let is_known = from.count().is_some() && to.count().is_some();
        let is_from_single = from.count() == Some(1) && from.numeric().is_some();
        return (dialect == Dialect::Hlsl && is_known && is_from_single).then_some(1 << 12);
    };
    let numbers = match (a.of, b.of) {
        (a, b) if a == b => 0,
        _ if dialect == Dialect::Glsl => {
            let is_wider = a.of < b.of && a.of != Scalar::Bool;
            if !is_wider || a.of.is_float() && !b.of.is_float() {
                return None;
            }
            1 + b.of as u32
        }
        (a, b) if a.is_integer() && b.is_integer() => 2,
        (a, b) if a.is_float() && b.is_float() => 1 + u32::from(a > b),
        (Scalar::Bool, _) => 6,
        (_, Scalar::Bool) => 8,
        (a, _) if a.is_float() => 7,
        _ => 4,
    };
    let shape = match (a.shape, b.shape) {
        (x, y) if x == y => 0,
        _ if dialect == Dialect::Glsl => return None,
        (Shape::Scalar, _) => 32,
        (_, Shape::Scalar) => 256,
        (Shape::Vector(x), Shape::Vector(y)) if x > y => 128 + u32::from(x - y),
        (
            Shape::Matrix {
                vectors: v,
                length: l,
            },
            Shape::Matrix { vectors, length },
        ) if v >= vectors && l >= length => 128,
        _ if a.count() == b.count() => 64,
        _ => return None,
    };
    Some(numbers + shape)
}

/// The bits an instruction gives when all its arguments' are known.
fn folded(opcode: u16, of: Numeric, arguments: &[&Operand]) -> Option<Rc<[u64]>> {
    if let Some((alu, is_swapped, is_opposite)) = simple(opcode) {
        return fold_each(alu, of, arguments, is_swapped, is_opposite);
    }
    if let Some(alu) = conversion(opcode) {
        return fold_each(alu, of, arguments, false, false);
    }
    match opcode {
        code::FLOAT_SUBTRACT => {
            let width = arguments.get(1)?.numeric().of.width();
            let known = [arguments[0].known()?, arguments[1].known()?];
            Some(
                known[0]
                    .iter()
                    .zip(&**known[1])
                    .map(|(&a, &b)| {
                        let negated = fold::fold(Alu::FNeg, &[(b, width)], width);
                        fold::fold(Alu::FAdd, &[(a, width), (negated, width)], width)
                    })
                    .collect(),
            )
        }
        code::SHIFT_LEFT => fold_each(Alu::ShiftLeft, of, arguments, false, false),
        code::SHIFT_RIGHT => fold_each(Alu::ShiftRight, of, arguments, false, false),
        code::SHIFT_RIGHT_SIGNED => fold_each(Alu::ShiftRightSigned, of, arguments, false, false),
        code::SELECT => {
            let [chosen, yes, no] = arguments else {
                return None;
            };
            let (chosen, yes, no) = (chosen.known()?, yes.known()?, no.known()?);
            Some(
                (0..yes.len())
                    .map(|index| {
                        let is_yes = chosen[index.min(chosen.len() - 1)] != 0;
                        if is_yes { yes[index] } else { no[index] }
                    })
                    .collect(),
            )
        }
        _ => None,
    }
}

fn fold_each(
    alu: Alu,
    of: Numeric,
    arguments: &[&Operand],
    is_swapped: bool,
    is_opposite: bool,
) -> Option<Rc<[u64]>> {
    let known: Vec<_> = arguments
        .iter()
        .map(|argument| Some((argument.known()?, argument.numeric().of.width())))
        .collect::<Option<_>>()?;
    if known.len() != alu.arity() {
        return None;
    }
    (0..of.count() as usize)
        .map(|index| {
            let mut own: Vec<_> = known
                .iter()
                .map(|(bits, width)| Some((*bits.get(index)?, *width)))
                .collect::<Option<_>>()?;
            if is_swapped {
                own.reverse();
            }
            let bits = fold::fold(alu, &own, of.of.width());
            Some(bits ^ u64::from(is_opposite))
        })
        .collect()
}
