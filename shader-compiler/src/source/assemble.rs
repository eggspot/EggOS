//! Writes the instructions of a module: its types and constants, each once, its variables,
//! and its functions.

use super::types::{
    BufferKind, BufferType, ImageDimension, ImageType, Layout, Numeric, Rule, Scalar, Shape, Type,
};
use crate::ir::{Stage, Width};
use crate::spirv::numbers::{class, decoration, op};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;

pub(crate) type Id = u32;

const MAGIC: u32 = 0x0723_0203;
const VERSION: u32 = 0x0001_0600;

/// Appends an instruction to `list`.
pub(crate) fn put(list: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
    let words = crate::ir::number(operands.len() + 1);
    list.push(words << 16 | u32::from(opcode));
    list.extend_from_slice(operands);
}

/// `text` as an instruction's words, a zero after it.
fn text_words(text: &str) -> Vec<u32> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.resize((bytes.len() / 4 + 1) * 4, 0);
    bytes
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

/// A variable whose type may still change until the module is whole.
#[derive(Debug, Clone)]
struct Variable {
    id: Id,
    class: u32,
    of: Type,
    layout: Option<Layout>,
    initial: Option<Id>,
}

/// The type a struct is written as.
type Written = (u32, Option<Layout>);

/// A module being written.
#[derive(Debug)]
pub(crate) struct Assembler {
    next: Id,
    /// GLSL's extended instruction set.
    pub functions_set: Id,
    modes: Vec<u32>,
    annotations: Vec<u32>,
    globals: Vec<u32>,
    functions: Vec<u32>,
    known: BTreeMap<Vec<u32>, Id>,
    structs: BTreeMap<Written, Id>,
    blocks: BTreeMap<Written, Id>,
    arrays: BTreeMap<(Id, Option<u32>, u32), Id>,
    variables: Vec<Variable>,
    pub entry: Id,
}

impl Assembler {
    pub fn new() -> Self {
        Self {
            next: 3,
            functions_set: 1,
            modes: Vec::new(),
            annotations: Vec::new(),
            globals: Vec::new(),
            functions: Vec::new(),
            known: BTreeMap::new(),
            structs: BTreeMap::new(),
            blocks: BTreeMap::new(),
            arrays: BTreeMap::new(),
            variables: Vec::new(),
            entry: 2,
        }
    }

    pub fn id(&mut self) -> Id {
        self.next += 1;
        self.next - 1
    }

    pub fn mode(&mut self, mode: u32, operands: &[u32]) {
        let all = [&[self.entry, mode], operands].concat();
        put(&mut self.modes, op::EXECUTION_MODE, &all);
    }

    pub fn decorate(&mut self, id: Id, kind: u32, operands: &[u32]) {
        let all = [&[id, kind], operands].concat();
        put(&mut self.annotations, op::DECORATE, &all);
    }

    pub fn decorate_member(&mut self, id: Id, member: u32, kind: u32, operands: &[u32]) {
        let all = [&[id, member, kind], operands].concat();
        put(&mut self.annotations, op::MEMBER_DECORATE, &all);
    }

    pub fn add_function(&mut self, words: &[u32]) {
        self.functions.extend_from_slice(words);
    }

    /// The global of this instruction, whose id goes after `before` operands.
    fn global(&mut self, opcode: u16, before: usize, operands: &[u32]) -> Id {
        let mut key = alloc::vec![u32::from(opcode)];
        key.extend_from_slice(operands);
        if let Some(&id) = self.known.get(&key) {
            return id;
        }
        let id = self.id();
        let mut all = operands.to_vec();
        all.insert(before, id);
        put(&mut self.globals, opcode, &all);
        self.known.insert(key, id);
        id
    }

    pub fn void(&mut self) -> Id {
        self.global(19, 0, &[])
    }

    pub fn scalar(&mut self, of: Scalar) -> Id {
        let bits = of.width().bits();
        match of {
            Scalar::Bool => self.global(20, 0, &[]),
            _ if of.is_float() => self.global(22, 0, &[bits]),
            _ => self.global(21, 0, &[bits, u32::from(of.is_signed())]),
        }
    }

    fn vector(&mut self, of: Scalar, count: u32) -> Id {
        let element = self.scalar(of);
        match count {
            1 => element,
            _ => self.global(23, 0, &[element, count]),
        }
    }

    pub fn array(&mut self, element: Id, length: Option<u32>, stride: u32) -> Id {
        if let Some(&id) = self.arrays.get(&(element, length, stride)) {
            return id;
        }
        let count = length.map(|length| self.number(length));
        let id = self.id();
        match count {
            Some(count) => put(&mut self.globals, 28, &[id, element, count]),
            None => put(&mut self.globals, 29, &[id, element]),
        }
        if stride != 0 {
            self.decorate(id, decoration::ARRAY_STRIDE, &[stride]);
        }
        self.arrays.insert((element, length, stride), id);
        id
    }

    /// The type of a number as it lies in memory.
    pub fn stored_scalar(of: Scalar, layout: Layout) -> Scalar {
        match (layout.rule, of) {
            (Rule::Registers, _) => Scalar::Float,
            (_, Scalar::Bool) => Scalar::Uint,
            _ => of,
        }
    }

    pub fn numeric(&mut self, of: Numeric) -> Id {
        match of.shape {
            Shape::Scalar => self.scalar(of.of),
            Shape::Vector(count) => self.vector(of.of, count.into()),
            Shape::Matrix { vectors, length } => {
                let vector = self.vector(of.of, length.into());
                match vectors == 1 || length == 1 {
                    true => self.array(vector, Some(vectors.into()), 0),
                    false => self.global(24, 0, &[vector, vectors.into()]),
                }
            }
        }
    }

    /// A matrix in memory with one row or one column, which SPIR-V has no matrix for.
    fn thin_matrix(&mut self, of: Scalar, vectors: u8, length: u8, layout: Layout) -> Id {
        let (_, stored) = layout.stored(vectors, length);
        let stride = layout.matrix_stride(of, stored);
        let (inner, outer) = match layout.is_interleaved {
            true => (stride, of.bytes()),
            false => (of.bytes(), stride),
        };
        let element = self.scalar(of);
        let vector = match length {
            1 => element,
            _ if inner == of.bytes() => self.vector(of, length.into()),
            _ => self.array(element, Some(length.into()), inner),
        };
        self.array(vector, Some(vectors.into()), outer)
    }

    /// The instruction for a type, as it lies in memory when `layout` says how.
    pub fn type_of(&mut self, of: &Type, layout: Option<Layout>) -> Id {
        match of {
            Type::Void | Type::Text | Type::Stream(..) => self.void(),
            Type::Numeric(numeric) => {
                let stored = match layout {
                    Some(layout) => numeric.with(Self::stored_scalar(numeric.of, layout)),
                    None => *numeric,
                };
                match (stored.shape, layout) {
                    (Shape::Matrix { vectors, length }, Some(layout))
                        if vectors == 1 || length == 1 =>
                    {
                        self.thin_matrix(stored.of, vectors, length, layout)
                    }
                    _ => self.numeric(stored),
                }
            }
            Type::Array(element, length) => {
                let inner = self.type_of(element, layout);
                let stride = layout.map_or(0, |layout| layout.stride(element));
                self.array(inner, *length, stride)
            }
            Type::Struct(of) => {
                if let Some(&id) = self.structs.get(&(of.number, layout)) {
                    return id;
                }
                let id = self.write_struct(of, layout);
                self.structs.insert((of.number, layout), id);
                id
            }
            Type::Image(image) => self.image(*image),
            Type::Sampler { .. } => self.global(26, 0, &[]),
            Type::Buffer(buffer) => self.buffer(buffer),
            Type::Counter | Type::Subroutine(_) => self.scalar(Scalar::Uint),
        }
    }

    fn write_struct(&mut self, of: &Rc<super::types::Struct>, layout: Option<Layout>) -> Id {
        let own = |member| layout.map(|layout| layout.of(member));
        let members: Vec<Id> = of
            .members
            .iter()
            .map(|member| self.type_of(&member.of, own(member)))
            .collect();
        let id = self.id();
        put(&mut self.globals, 30, &[&[id], &members[..]].concat());
        let Some(layout) = layout else {
            return id;
        };
        for (index, (member, offset)) in (0..).zip(of.members.iter().zip(layout.offsets(of))) {
            self.decorate_member(id, index, decoration::OFFSET, &[offset]);
            self.decorate_matrix(id, index, &member.of, layout.of(member));
            for (word, kind) in [
                ("coherent", decoration::COHERENT),
                ("volatile", decoration::VOLATILE),
            ] {
                if member.marks.has(word) {
                    self.decorate_member(id, index, kind, &[]);
                }
            }
        }
        id
    }

    fn decorate_matrix(&mut self, id: Id, index: u32, of: &Type, layout: Layout) {
        let Type::Numeric(Numeric {
            of,
            shape: Shape::Matrix { vectors, length },
        }) = of.innermost()
        else {
            return;
        };
        let (_, stored) = layout.stored(*vectors, *length);
        let stride = layout.matrix_stride(Self::stored_scalar(*of, layout), stored);
        self.decorate_member(id, index, decoration::MATRIX_STRIDE, &[stride]);
        if layout.is_interleaved {
            self.decorate_member(id, index, decoration::ROW_MAJOR, &[]);
        }
    }

    /// The struct of a buffer that holds only `of`: an array to its end, or a struct.
    pub fn block(&mut self, of: &Type, layout: Layout) -> Id {
        if let Type::Struct(inner) = of {
            let key = (inner.number, Some(layout));
            if let Some(&id) = self.blocks.get(&key) {
                return id;
            }
            let id = self.write_struct(inner, Some(layout));
            self.decorate(id, decoration::BLOCK, &[]);
            self.blocks.insert(key, id);
            return id;
        }
        let element = self.type_of(of, Some(layout));
        let mut key = alloc::vec![30, element, u32::from(layout.is_interleaved)];
        key.push(layout.matrix_stride(Scalar::Float, 4));
        if let Some(&id) = self.known.get(&key) {
            return id;
        }
        let id = self.id();
        put(&mut self.globals, 30, &[id, element]);
        self.decorate_member(id, 0, decoration::OFFSET, &[0]);
        self.decorate_matrix(id, 0, of, layout);
        self.decorate(id, decoration::BLOCK, &[]);
        self.known.insert(key, id);
        id
    }

    fn buffer(&mut self, buffer: &BufferType) -> Id {
        let (of, layout) = buffer.content();
        self.block(&of, layout)
    }

    fn image(&mut self, image: ImageType) -> Id {
        let sampled = self.scalar(image.of);
        let dimension = match image.dimension {
            ImageDimension::One => 0,
            ImageDimension::Two => 1,
            ImageDimension::Three => 2,
            ImageDimension::Cube => 3,
            ImageDimension::Rectangle => 4,
            ImageDimension::Buffer => 5,
        };
        let own = [
            sampled,
            dimension,
            u32::from(image.is_shadow),
            u32::from(image.is_arrayed),
            u32::from(image.is_multisampled),
            if image.is_storage { 2 } else { 1 },
            image.format,
        ];
        let plain = self.global(25, 0, &own);
        match image.has_sampler {
            true => self.global(27, 0, &[plain]),
            false => plain,
        }
    }

    pub fn pointer(&mut self, class: u32, to: Id) -> Id {
        self.global(32, 0, &[class, to])
    }

    /// The constant with these bits.
    pub fn constant(&mut self, of: Scalar, bits: u64) -> Id {
        let id = self.scalar(of);
        match of.width() {
            Width::Bool if bits != 0 => self.global(41, 1, &[id]),
            Width::Bool => self.global(42, 1, &[id]),
            Width::W64 => self.global(43, 1, &[id, bits as u32, (bits >> 32) as u32]),
            _ => self.global(43, 1, &[id, bits as u32]),
        }
    }

    pub fn number(&mut self, value: u32) -> Id {
        self.constant(Scalar::Uint, value.into())
    }

    /// The constant of any type whose numbers have these bits.
    pub fn composite(&mut self, of: &Type, bits: &[u64]) -> Id {
        if let Type::Numeric(Numeric {
            of,
            shape: Shape::Scalar,
        }) = of
        {
            return self.constant(*of, bits.first().copied().unwrap_or(0));
        }
        let id = self.type_of(of, None);
        if bits.iter().all(|&bits| bits == 0) {
            return self.global(46, 1, &[id]);
        }
        let mut operands = alloc::vec![id];
        for (scalar, &bits) in of.scalars().into_iter().zip(bits) {
            operands.push(self.constant(scalar, bits));
        }
        self.global(44, 1, &operands)
    }

    pub fn undefined(&mut self, of: &Type) -> Id {
        let of = self.type_of(of, None);
        self.global(1, 1, &[of])
    }

    /// A variable of the module.
    pub fn variable(
        &mut self,
        class: u32,
        of: Type,
        layout: Option<Layout>,
        initial: Option<Id>,
    ) -> Id {
        let id = self.id();
        self.variables.push(Variable {
            id,
            class,
            of,
            layout,
            initial,
        });
        id
    }

    /// Gives a variable declared before another type, now that its length is known.
    pub fn retype(&mut self, id: Id, of: Type) {
        let found = self.variables.iter_mut().find(|variable| variable.id == id);
        if let Some(variable) = found {
            variable.of = of;
        }
    }

    /// The whole module, with the entry point `main` of `stage` that names `interface`.
    pub fn finish(mut self, stage: Stage, interface: &[Id]) -> Vec<u32> {
        for variable in core::mem::take(&mut self.variables) {
            let is_block = matches!(variable.class, class::UNIFORM | class::STORAGE_BUFFER);
            let of = match (variable.layout, &variable.of) {
                (Some(layout), Type::Array(element, length)) if is_block => {
                    let inner = self.block(element, layout);
                    self.array(inner, *length, 0)
                }
                (Some(layout), of) if is_block => self.block(of, layout),
                (layout, of) => self.type_of(of, layout),
            };
            let pointer = self.pointer(variable.class, of);
            let mut operands = alloc::vec![pointer, variable.id, variable.class];
            operands.extend(variable.initial);
            put(&mut self.globals, op::VARIABLE, &operands);
        }
        let mut words = alloc::vec![MAGIC, VERSION, 0, self.next, 0];
        let set = [&[self.functions_set], &text_words("GLSL.std.450")[..]].concat();
        put(&mut words, op::EXTENDED_IMPORT, &set);
        let mut entry = alloc::vec![crate::spirv::model_of(stage), self.entry];
        entry.extend(text_words("main"));
        entry.extend_from_slice(interface);
        put(&mut words, op::ENTRY_POINT, &entry);
        words.append(&mut self.modes);
        words.append(&mut self.annotations);
        words.append(&mut self.globals);
        words.append(&mut self.functions);
        words
    }
}

impl BufferType {
    /// What the buffer's memory holds, and how it lies.
    pub(crate) fn content(&self) -> (Type, Layout) {
        let layout = |rule| Layout {
            rule,
            is_interleaved: !self.by_rows,
        };
        match self.kind {
            BufferKind::Constants | BufferKind::Texture => {
                (self.element.clone(), layout(Rule::Constants))
            }
            BufferKind::Raw => {
                let words = Type::array(Type::scalar(Scalar::Uint), None);
                (words, layout(Rule::Tight))
            }
            _ => (Type::array(self.element.clone(), None), layout(Rule::Tight)),
        }
    }
}
