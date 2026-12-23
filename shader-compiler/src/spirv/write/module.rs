//! The parts of a module being written: what it needs, its types and constants, each once, its
//! variables, and the order SPIR-V wants them in.

use super::number::{capability, code};
use crate::ir::{Number, Width};
use crate::spirv::module::decoration;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

pub(super) type Id = u32;

const MAGIC: u32 = 0x0723_0203;
const VERSION: u32 = 0x0001_0600;
const FUNCTIONS: Id = 1;
const MAIN: Id = 2;
const FIRST_FREE: Id = 3;
const PHYSICAL_STORAGE_BUFFER64: u32 = 5348;
const VULKAN_MEMORY_MODEL: u32 = 3;

/// Appends an instruction to `list`.
pub(crate) fn put(list: &mut Vec<u32>, opcode: u16, operands: &[u32]) {
    let words = crate::ir::number(operands.len() + 1);
    list.push(words << 16 | u32::from(opcode));
    list.extend_from_slice(operands);
}

/// Appends an instruction with a result `id` of type `of`.
pub(super) fn put_result(list: &mut Vec<u32>, opcode: u16, of: Id, id: Id, operands: &[u32]) {
    let words = crate::ir::number(operands.len() + 3);
    list.extend([words << 16 | u32::from(opcode), of, id]);
    list.extend_from_slice(operands);
}

/// `text` as an instruction's words, a zero after it.
pub(crate) fn text_words(text: &str) -> Vec<u32> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.resize((bytes.len() / 4 + 1) * 4, 0);
    bytes
        .chunks_exact(4)
        .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

/// Every part but the functions.
#[derive(Debug)]
pub(super) struct Module {
    next: Id,
    capabilities: BTreeSet<u32>,
    extensions: BTreeSet<&'static str>,
    modes: Vec<u32>,
    annotations: Vec<u32>,
    globals: Vec<u32>,
    known: BTreeMap<Vec<u32>, Id>,
    interface: Vec<Id>,
}

impl Module {
    pub fn new() -> Self {
        Self {
            next: FIRST_FREE,
            capabilities: BTreeSet::from([
                capability::SHADER,
                capability::VULKAN_MEMORY_MODEL,
                capability::PHYSICAL_STORAGE_BUFFER_ADDRESSES,
            ]),
            extensions: BTreeSet::new(),
            modes: Vec::new(),
            annotations: Vec::new(),
            globals: Vec::new(),
            known: BTreeMap::new(),
            interface: Vec::new(),
        }
    }

    pub fn id(&mut self) -> Id {
        self.next += 1;
        self.next - 1
    }

    pub fn need(&mut self, capability: u32) {
        self.capabilities.insert(capability);
    }

    pub fn needs(&self, capability: u32) -> bool {
        self.capabilities.contains(&capability)
    }

    /// Needs `capability`, which came with the extension `name`.
    pub fn need_extension(&mut self, capability: u32, name: &'static str) {
        self.need(capability);
        self.extensions.insert(name);
    }

    pub fn mode(&mut self, mode: u32, operands: &[u32]) {
        put(
            &mut self.modes,
            code::EXECUTION_MODE,
            &[&[MAIN, mode], operands].concat(),
        );
    }

    pub fn decorate(&mut self, id: Id, kind: u32, operands: &[u32]) {
        put(
            &mut self.annotations,
            code::DECORATE,
            &[&[id, kind], operands].concat(),
        );
    }

    /// The type `opcode` and `operands` describe; `mark` tells apart those that differ only in
    /// their decorations.
    fn kind_of(&mut self, opcode: u16, operands: &[u32], mark: u32) -> (Id, bool) {
        let key = [&[u32::from(opcode), mark], operands].concat();
        if let Some(&id) = self.known.get(&key) {
            return (id, false);
        }
        let id = self.id();
        self.known.insert(key, id);
        put(&mut self.globals, opcode, &[&[id], operands].concat());
        (id, true)
    }

    fn plain(&mut self, opcode: u16, operands: &[u32]) -> Id {
        self.kind_of(opcode, operands, 0).0
    }

    pub fn void(&mut self) -> Id {
        self.plain(code::TYPE_VOID, &[])
    }

    pub fn truth(&mut self) -> Id {
        self.plain(code::TYPE_BOOL, &[])
    }

    pub fn integer(&mut self, width: Width, is_signed: bool) -> Id {
        match width {
            Width::W8 => self.need(capability::INT8),
            Width::W16 => self.need(capability::INT16),
            Width::W64 => self.need(capability::INT64),
            Width::Bool | Width::W32 => {}
        }
        self.plain(code::TYPE_INT, &[width.bits(), u32::from(is_signed)])
    }

    pub fn word(&mut self) -> Id {
        self.integer(Width::W32, false)
    }

    pub fn float(&mut self, width: Width) -> Id {
        match width {
            Width::W16 => self.need(capability::FLOAT16),
            Width::W64 => self.need(capability::FLOAT64),
            _ => {}
        }
        self.plain(code::TYPE_FLOAT, &[width.bits()])
    }

    pub fn single(&mut self) -> Id {
        self.float(Width::W32)
    }

    /// The type `number` has in `width` bits.
    pub fn number(&mut self, number: Number, width: Width) -> Id {
        match number {
            Number::Float => self.float(width),
            Number::Signed => self.integer(width, true),
            Number::Unsigned => self.integer(width, false),
        }
    }

    /// `count` of `of`, which is `of` itself when it is one.
    pub fn vector(&mut self, of: Id, count: usize) -> Id {
        match count {
            1 => of,
            _ => self.plain(code::TYPE_VECTOR, &[of, crate::ir::number(count)]),
        }
    }

    /// Four columns of three floats, as a ray's transforms are.
    pub fn transform(&mut self) -> Id {
        let single = self.single();
        let column = self.vector(single, 3);
        self.plain(code::TYPE_MATRIX, &[column, 4])
    }

    pub fn array(&mut self, of: Id, count: u32) -> Id {
        let count = self.word_constant(count);
        self.plain(code::TYPE_ARRAY, &[of, count])
    }

    /// An array as long as what it is bound to.
    pub fn open_array(&mut self, of: Id) -> Id {
        self.need(capability::RUNTIME_DESCRIPTOR_ARRAY);
        self.plain(code::TYPE_RUNTIME_ARRAY, &[of])
    }

    /// A block of `count` values of `of`, each `bytes` after the one before it.
    pub fn block(&mut self, of: Id, bytes: u32, count: u32) -> Id {
        let count = self.word_constant(count);
        let (array, is_new) = self.kind_of(code::TYPE_ARRAY, &[of, count], bytes);
        if is_new {
            self.decorate(array, decoration::ARRAY_STRIDE, &[bytes]);
        }
        let (block, is_new) = self.kind_of(code::TYPE_STRUCT, &[array], 1);
        if is_new {
            self.decorate(block, decoration::BLOCK, &[]);
            put(
                &mut self.annotations,
                code::MEMBER_DECORATE,
                &[block, 0, decoration::OFFSET, 0],
            );
        }
        block
    }

    /// A result of two parts.
    pub fn pair(&mut self, first: Id, second: Id) -> Id {
        self.plain(code::TYPE_STRUCT, &[first, second])
    }

    pub fn pointer(&mut self, class: u32, to: Id) -> Id {
        self.plain(code::TYPE_POINTER, &[class, to])
    }

    pub fn image(&mut self, operands: &[u32]) -> Id {
        self.plain(code::TYPE_IMAGE, operands)
    }

    pub fn sampled_image(&mut self, image: Id) -> Id {
        self.plain(code::TYPE_SAMPLED_IMAGE, &[image])
    }

    pub fn sampler(&mut self) -> Id {
        self.plain(code::TYPE_SAMPLER, &[])
    }

    pub fn acceleration_structure(&mut self) -> Id {
        self.plain(code::TYPE_ACCELERATION_STRUCTURE, &[])
    }

    pub fn ray_query(&mut self) -> Id {
        self.plain(code::TYPE_RAY_QUERY, &[])
    }

    fn valued(&mut self, opcode: u16, of: Id, operands: &[u32]) -> Id {
        let key = [&[u32::from(opcode), of], operands].concat();
        if let Some(&id) = self.known.get(&key) {
            return id;
        }
        let id = self.id();
        self.known.insert(key, id);
        put_result(&mut self.globals, opcode, of, id, operands);
        id
    }

    /// The constant of type `of` with these bits; `width` is the type's.
    fn constant_of(&mut self, of: Id, bits: u64, width: Width) -> Id {
        let halves = [bits as u32, (bits >> 32) as u32];
        let count = match width {
            Width::W64 => 2,
            _ => 1,
        };
        self.valued(code::CONSTANT, of, &halves[..count])
    }

    pub fn constant(&mut self, bits: u64, width: Width) -> Id {
        if width == Width::Bool {
            let of = self.truth();
            let opcode = match bits & 1 {
                0 => code::CONSTANT_FALSE,
                _ => code::CONSTANT_TRUE,
            };
            return self.valued(opcode, of, &[]);
        }
        let of = self.integer(width, false);
        self.constant_of(of, bits & width.mask(), width)
    }

    pub fn word_constant(&mut self, value: u32) -> Id {
        self.constant(u64::from(value), Width::W32)
    }

    /// The float whose bits these are.
    pub fn float_constant(&mut self, bits: u64, width: Width) -> Id {
        let of = self.float(width);
        self.constant_of(of, bits & width.mask(), width)
    }

    pub fn single_constant(&mut self, value: f32) -> Id {
        self.float_constant(u64::from(value.to_bits()), Width::W32)
    }

    pub fn composite(&mut self, of: Id, parts: &[Id]) -> Id {
        self.valued(code::CONSTANT_COMPOSITE, of, parts)
    }

    pub fn zero(&mut self, of: Id) -> Id {
        self.valued(code::CONSTANT_NULL, of, &[])
    }

    /// A variable every part of the module can reach.
    pub fn variable(&mut self, class: u32, of: Id, initial: Option<Id>) -> Id {
        let pointer = self.pointer(class, of);
        let id = self.id();
        let operands: Vec<u32> = core::iter::once(class).chain(initial).collect();
        put_result(&mut self.globals, code::VARIABLE, pointer, id, &operands);
        self.interface.push(id);
        id
    }

    /// The whole module, for the execution model `model` and with `body` as its entry point.
    pub fn finish(mut self, model: u32, body: &[u32]) -> Vec<u32> {
        let void = self.void();
        let of_main = self.plain(code::TYPE_FUNCTION, &[void]);
        let mut words = alloc::vec![MAGIC, VERSION, 0, self.next, 0];
        for &capability in &self.capabilities {
            put(&mut words, code::CAPABILITY, &[capability]);
        }
        for name in &self.extensions {
            put(&mut words, code::EXTENSION, &text_words(name));
        }
        let set = [&[FUNCTIONS], &*text_words("GLSL.std.450")].concat();
        put(&mut words, code::EXT_INST_IMPORT, &set);
        put(
            &mut words,
            code::MEMORY_MODEL,
            &[PHYSICAL_STORAGE_BUFFER64, VULKAN_MEMORY_MODEL],
        );
        let name = text_words("main");
        let entry = [&[model, MAIN], &*name, &*self.interface].concat();
        put(&mut words, code::ENTRY_POINT, &entry);
        words.extend(self.modes);
        words.extend(self.annotations);
        words.extend(self.globals);
        put_result(&mut words, code::FUNCTION, void, MAIN, &[0, of_main]);
        words.extend_from_slice(body);
        put(&mut words, code::FUNCTION_END, &[]);
        words
    }
}

/// The operands of a function of GLSL.std.450.
pub(super) fn function_operands(function: u32, arguments: &[Id]) -> Vec<u32> {
    [&[FUNCTIONS, function], arguments].concat()
}
