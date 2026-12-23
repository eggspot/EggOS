//! What the records of a module mean.

use super::Malformed;
use super::stream::{self, Block, Item, Record};
use crate::ir::Width;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

mod block {
    pub const MODULE: u32 = 8;
    pub const ATTRIBUTE_GROUPS: u32 = 10;
    pub const CONSTANTS: u32 = 11;
    pub const FUNCTION: u32 = 12;
    pub const NAMES: u32 = 14;
    pub const METADATA: u32 = 15;
    pub const ATTACHMENTS: u32 = 16;
    pub const TYPES: u32 = 17;
    pub const METADATA_KINDS: u32 = 22;
    pub const STRING_TABLE: u32 = 23;
}

/// The most cells one type is counted to have.
const MOST_CELLS: u64 = 1 << 24;

/// A type, by its place in [`Module::types`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    Void,
    Float(Width),
    Integer(u32),
    /// What it points to, when the module still says so, and the kind of memory.
    Pointer {
        to: Option<u32>,
        space: u32,
    },
    Array {
        element: u32,
        count: u64,
    },
    Vector {
        element: u32,
        count: u64,
    },
    Struct {
        fields: Vec<u32>,
        /// Whether its fields follow each other without gaps.
        is_packed: bool,
    },
    Function {
        result: u32,
        parameters: Vec<u32>,
    },
    /// Labels, metadata and what no shader computes with.
    Other,
}

/// How two numbers become one; the type says whether they are floats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOperation {
    Add,
    Subtract,
    Multiply,
    DivideUnsigned,
    /// Floats divide with it too.
    DivideSigned,
    RemainderUnsigned,
    RemainderSigned,
    ShiftLeft,
    ShiftRight,
    ShiftRightSigned,
    And,
    Or,
    Xor,
}

/// A constant of a type; values are named by number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Constant {
    Null,
    Undefined,
    /// A number's bits, cut to its width when used.
    Bits(u64),
    /// The values of its parts.
    Parts(Vec<u32>),
    /// The bits of its numbers.
    Data(Vec<u64>),
    Cast {
        operation: u32,
        value: u32,
    },
    Element {
        base: u32,
        pointer: u32,
        indices: Vec<u32>,
    },
    /// One that is computed in a way no shader needs.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub of: u32,
    pub space: u32,
    pub is_constant: bool,
    pub initial: Option<u32>,
}

/// A value every function sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Global {
    Variable(Variable),
    /// By its place in [`Module::functions`].
    Function(usize),
    Constant {
        of: u32,
        constant: Constant,
    },
    Other,
}

/// What an instruction is marked with beside its operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Marks {
    /// The metadata kinds attached to it that a front end asked for, a bit each.
    pub kinds: u32,
    /// The freedoms its floats have; none means exact.
    pub fast: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instruction {
    Binary {
        operation: BinaryOperation,
        a: u32,
        b: u32,
        is_float: bool,
    },
    Negate(u32),
    Cast {
        operation: u32,
        value: u32,
        to: u32,
    },
    /// The address of a part of what `pointer` points to, a `base`.
    Element {
        base: u32,
        pointer: u32,
        indices: Vec<u32>,
    },
    Select {
        condition: u32,
        a: u32,
        b: u32,
    },
    ExtractElement {
        vector: u32,
        index: u32,
    },
    InsertElement {
        vector: u32,
        element: u32,
        index: u32,
    },
    Shuffle {
        a: u32,
        b: u32,
        mask: u32,
    },
    Compare {
        predicate: u32,
        a: u32,
        b: u32,
    },
    /// The cells of an aggregate from `first` on.
    ExtractValue {
        value: u32,
        first: usize,
        count: usize,
    },
    InsertValue {
        into: u32,
        value: u32,
        first: usize,
    },
    Phi {
        of: u32,
        /// Each value and the block it comes from.
        sources: Vec<(u32, usize)>,
    },
    Allocate {
        of: u32,
    },
    Load {
        of: u32,
        pointer: u32,
    },
    Store {
        pointer: u32,
        value: u32,
    },
    Modify {
        operation: u32,
        pointer: u32,
        value: u32,
    },
    CompareExchange {
        pointer: u32,
        compare: u32,
        new: u32,
    },
    Fence,
    Copy(u32),
    Call {
        function: u32,
        arguments: Vec<u32>,
        /// The type it gives back.
        result: u32,
    },
    Return(Option<u32>),
    Jump(usize),
    Branch {
        condition: u32,
        yes: usize,
        no: usize,
    },
    Switch {
        value: u32,
        cases: Vec<(u32, usize)>,
        default: usize,
    },
    Unreachable,
}

impl Instruction {
    fn is_terminator(&self) -> bool {
        matches!(
            self,
            Instruction::Return(_)
                | Instruction::Jump(_)
                | Instruction::Branch { .. }
                | Instruction::Switch { .. }
                | Instruction::Unreachable
        )
    }
}

/// An instruction and the number of the value it gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub instruction: Instruction,
    pub result: Option<u32>,
    /// The type of that value, when the module has a number for it.
    pub of: Option<u32>,
    pub marks: Marks,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Function {
    pub name: String,
    pub result: u32,
    pub parameters: Vec<u32>,
    /// The constants of its own, each with its type; numbered after the parameters.
    pub constants: Vec<(u32, Constant)>,
    /// Empty for one that is only declared.
    pub blocks: Vec<Vec<Step>>,
}

/// A node of the module's metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Metadata {
    Text(String),
    Value(u32),
    Node(Vec<Option<u32>>),
    Other,
}

/// A module of LLVM's intermediate language.
#[derive(Debug, Clone, Default)]
pub struct Module {
    pub types: Vec<Type>,
    pub globals: Vec<Global>,
    pub functions: Vec<Function>,
    pub metadata: Vec<Metadata>,
    /// The lists of nodes with a name.
    pub named: BTreeMap<String, Vec<u32>>,
    /// The attributes of functions that are texts, with what they are set to.
    pub attributes: Vec<(String, String)>,
}

/// The type an instruction gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Given {
    Nothing,
    Type(u32),
    Pointer,
    Vector {
        element: u32,
    },
    Truth,
    /// A value and whether it was exchanged.
    Exchanged(u32),
}

fn small(value: u64) -> Result<u32, Malformed> {
    u32::try_from(value).map_err(|_| Malformed)
}

fn letters(values: &[u64]) -> String {
    let bytes: Vec<u8> = values.iter().map(|&value| value as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A number whose sign is its lowest bit.
fn signed(value: u64) -> i64 {
    match value & 1 {
        0 => (value >> 1) as i64,
        _ if value == 1 => i64::MIN,
        _ => -((value >> 1) as i64),
    }
}

impl Module {
    /// The module in `bytes`; `kinds` are the names of the metadata kinds
    /// [`Marks::kinds`] has a bit for.
    ///
    /// # Errors
    /// When it breaks a rule of its format.
    pub fn read(bytes: &[u8], kinds: &[&str]) -> Result<Self, Malformed> {
        let blocks = stream::read(bytes)?;
        let whole = blocks
            .iter()
            .find(|found| found.id == block::MODULE)
            .ok_or(Malformed)?;
        let strings = blocks
            .iter()
            .find(|found| found.id == block::STRING_TABLE)
            .and_then(|table| table.records().next())
            .map_or(&[][..], |record| record.blob);
        let mut module = Self::default();
        let mut reader = ModuleReader {
            module: &mut module,
            strings: None,
            defined: Vec::new(),
            wanted_kinds: kinds,
            kinds: BTreeMap::new(),
        };
        let version = whole
            .records()
            .find(|record| record.code == 1)
            .and_then(|record| record.values.first());
        if version.is_some_and(|&version| version >= 2) {
            reader.strings = Some(strings);
        }
        for item in &whole.items {
            match item {
                Item::Record(record) => reader.record(record)?,
                Item::Block(inner) => reader.block(inner)?,
            }
        }
        let bodies: Vec<&Block<'_>> = whole.blocks(block::FUNCTION).collect();
        if bodies.len() > reader.defined.len() {
            return Err(Malformed);
        }
        let defined = core::mem::take(&mut reader.defined);
        let kinds = core::mem::take(&mut reader.kinds);
        for (function, body) in defined.into_iter().zip(bodies) {
            let read = read_body(&module, function, body, &kinds)?;
            let function = &mut module.functions[function];
            (function.constants, function.blocks) = read;
        }
        Ok(module)
    }

    /// The type `of`.
    pub fn of(&self, of: u32) -> Option<&Type> {
        self.types.get(of as usize)
    }

    /// The bits of a constant number.
    pub fn bits(&self, value: u32) -> Option<u64> {
        match self.globals.get(value as usize)? {
            Global::Constant { constant, .. } => match constant {
                Constant::Null => Some(0),
                Constant::Bits(bits) => Some(*bits),
                _ => None,
            },
            _ => None,
        }
    }

    /// How many numbers a type is made of.
    ///
    /// # Errors
    /// When it is made of itself or of too many.
    pub fn cells(&self, of: u32) -> Result<usize, Malformed> {
        self.count_cells(of, 0).map(|count| count as usize)
    }

    fn count_cells(&self, of: u32, depth: u32) -> Result<u64, Malformed> {
        if depth > 32 {
            return Err(Malformed);
        }
        let count = match self.of(of).ok_or(Malformed)? {
            Type::Void => 0,
            Type::Array { element, count } | Type::Vector { element, count } => self
                .count_cells(*element, depth + 1)?
                .checked_mul(*count)
                .ok_or(Malformed)?,
            Type::Struct { fields, .. } => {
                let mut whole = 0;
                for &field in fields {
                    whole += self.count_cells(field, depth + 1)?;
                }
                whole
            }
            _ => 1,
        };
        match count > MOST_CELLS {
            true => Err(Malformed),
            false => Ok(count),
        }
    }

    /// The type of part `index` of a type, and how many cells come before it.
    ///
    /// # Errors
    /// When there is no such part.
    pub fn part(&self, of: u32, index: u32) -> Result<(u32, usize), Malformed> {
        match self.of(of).ok_or(Malformed)? {
            Type::Array { element, count } | Type::Vector { element, count } => {
                if u64::from(index) >= *count {
                    return Err(Malformed);
                }
                Ok((*element, self.cells(*element)? * index as usize))
            }
            Type::Struct { fields, .. } => {
                let &field = fields.get(index as usize).ok_or(Malformed)?;
                let mut before = 0;
                for &field in &fields[..index as usize] {
                    before += self.cells(field)?;
                }
                Ok((field, before))
            }
            _ => Err(Malformed),
        }
    }

    /// The node `at`, when it is one.
    pub fn node(&self, at: Option<u32>) -> Option<&[Option<u32>]> {
        match self.metadata.get(at? as usize)? {
            Metadata::Node(parts) => Some(parts),
            _ => None,
        }
    }

    /// The text `at`, when it is one.
    pub fn text(&self, at: Option<u32>) -> Option<&str> {
        match self.metadata.get(at? as usize)? {
            Metadata::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The number of the value `at`, when it is one.
    pub fn value(&self, at: Option<u32>) -> Option<u32> {
        match self.metadata.get(at? as usize)? {
            Metadata::Value(value) => Some(*value),
            _ => None,
        }
    }

    /// The constant number `at`, when it is one.
    pub fn number(&self, at: Option<u32>) -> Option<u32> {
        self.bits(self.value(at)?).map(|bits| bits as u32)
    }
}

struct ModuleReader<'a, 'b> {
    module: &'b mut Module,
    /// The table names are in, from version 2 of the format on.
    strings: Option<&'a [u8]>,
    /// The functions that have a body, in the order of the bodies.
    defined: Vec<usize>,
    wanted_kinds: &'b [&'b str],
    /// The number of each wanted metadata kind, and its bit.
    kinds: BTreeMap<u64, u32>,
}

impl ModuleReader<'_, '_> {
    /// The name of a global value and the rest of its record.
    fn name<'r>(&self, values: &'r [u64]) -> Result<(String, &'r [u64]), Malformed> {
        let Some(strings) = self.strings else {
            return Ok((String::new(), values));
        };
        let [at, size, rest @ ..] = values else {
            return Err(Malformed);
        };
        let first = usize::try_from(*at).map_err(|_| Malformed)?;
        let size = usize::try_from(*size).map_err(|_| Malformed)?;
        let end = first.checked_add(size).ok_or(Malformed)?;
        let name = strings.get(first..end).ok_or(Malformed)?;
        Ok((String::from_utf8_lossy(name).into_owned(), rest))
    }

    fn record(&mut self, record: &Record<'_>) -> Result<(), Malformed> {
        const GLOBAL_VARIABLE: u32 = 7;
        const FUNCTION: u32 = 8;
        match record.code {
            GLOBAL_VARIABLE => {
                let (name, values) = self.name(&record.values)?;
                let [of, flags, initial, ..] = *values else {
                    return Err(Malformed);
                };
                let of = small(of)?;
                let (of, space) = match flags & 2 != 0 {
                    true => (of, (flags >> 2) as u32),
                    false => match self.module.of(of) {
                        Some(&Type::Pointer {
                            to: Some(to),
                            space,
                        }) => (to, space),
                        _ => return Err(Malformed),
                    },
                };
                self.module.globals.push(Global::Variable(Variable {
                    name,
                    of,
                    space,
                    is_constant: flags & 1 != 0,
                    initial: match initial {
                        0 => None,
                        initial => Some(small(initial - 1)?),
                    },
                }));
            }
            FUNCTION => {
                let (name, values) = self.name(&record.values)?;
                let [of, _, is_declared, ..] = *values else {
                    return Err(Malformed);
                };
                let mut of = small(of)?;
                if let Some(&Type::Pointer { to: Some(to), .. }) = self.module.of(of) {
                    of = to;
                }
                let Some(Type::Function { result, parameters }) = self.module.of(of) else {
                    return Err(Malformed);
                };
                let function = Function {
                    name,
                    result: *result,
                    parameters: parameters.clone(),
                    ..Function::default()
                };
                let place = self.module.functions.len();
                if is_declared == 0 {
                    self.defined.push(place);
                }
                self.module.functions.push(function);
                self.module.globals.push(Global::Function(place));
            }
            9 | 14 | 15 => self.module.globals.push(Global::Other),
            _ => {}
        }
        Ok(())
    }

    fn block(&mut self, inner: &Block<'_>) -> Result<(), Malformed> {
        match inner.id {
            block::TYPES => self.types(inner),
            block::CONSTANTS => {
                for (of, constant) in constants(self.module, inner)? {
                    self.module.globals.push(Global::Constant { of, constant });
                }
                Ok(())
            }
            block::NAMES => self.names(inner),
            block::METADATA | block::METADATA_KINDS => self.metadata(inner),
            block::ATTRIBUTE_GROUPS => {
                for record in inner.records().filter(|record| record.code == 3) {
                    self.attributes(record.values.get(2..).unwrap_or(&[]));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn attributes(&mut self, mut rest: &[u64]) {
        fn text(rest: &mut &[u64]) -> String {
            let end = rest.iter().position(|&value| value == 0);
            let end = end.unwrap_or(rest.len());
            let found = letters(&rest[..end]);
            *rest = rest.get(end + 1..).unwrap_or(&[]);
            found
        }
        while let [form, after @ ..] = rest {
            rest = after;
            match form {
                0 | 5 | 6 => rest = rest.get(1..).unwrap_or(&[]),
                1 => rest = rest.get(2..).unwrap_or(&[]),
                3 => {
                    text(&mut rest);
                }
                4 => {
                    let name = text(&mut rest);
                    let value = text(&mut rest);
                    self.module.attributes.push((name, value));
                }
                _ => return,
            }
        }
    }

    fn types(&mut self, inner: &Block<'_>) -> Result<(), Malformed> {
        for record in inner.records() {
            let values = &record.values;
            let at = |index: usize| values.get(index).copied().ok_or(Malformed);
            let list = |from: usize| -> Result<Vec<u32>, Malformed> {
                values
                    .get(from..)
                    .ok_or(Malformed)?
                    .iter()
                    .map(|&of| small(of))
                    .collect()
            };
            let of = match record.code {
                1 | 19 => continue,
                2 => Type::Void,
                3 => Type::Float(Width::W32),
                4 => Type::Float(Width::W64),
                10 => Type::Float(Width::W16),
                7 => Type::Integer(small(at(0)?)?),
                8 => Type::Pointer {
                    to: Some(small(at(0)?)?),
                    space: values.get(1).copied().unwrap_or(0) as u32,
                },
                25 => Type::Pointer {
                    to: None,
                    space: at(0)? as u32,
                },
                11 => Type::Array {
                    count: at(0)?,
                    element: small(at(1)?)?,
                },
                12 => Type::Vector {
                    count: at(0)?,
                    element: small(at(1)?)?,
                },
                18 | 20 => Type::Struct {
                    fields: list(1)?,
                    is_packed: at(0)? != 0,
                },
                21 => Type::Function {
                    result: small(at(1)?)?,
                    parameters: list(2)?,
                },
                _ => Type::Other,
            };
            self.module.types.push(of);
        }
        Ok(())
    }

    fn names(&mut self, inner: &Block<'_>) -> Result<(), Malformed> {
        for record in inner.records() {
            let skipped = match record.code {
                1 => 1,
                3 => 2,
                _ => continue,
            };
            let (Some(&value), Some(name)) = (record.values.first(), record.values.get(skipped..))
            else {
                return Err(Malformed);
            };
            let name = letters(name);
            match self.module.globals.get_mut(value as usize) {
                Some(Global::Variable(variable)) => variable.name = name,
                Some(&mut Global::Function(place)) => self.module.functions[place].name = name,
                _ => {}
            }
        }
        Ok(())
    }

    fn metadata(&mut self, inner: &Block<'_>) -> Result<(), Malformed> {
        let mut name = String::new();
        for record in inner.records() {
            let values = &record.values;
            let node = match record.code {
                1 => Metadata::Text(letters(values)),
                2 => Metadata::Value(small(*values.get(1).ok_or(Malformed)?)?),
                3 | 5 => Metadata::Node(
                    values
                        .iter()
                        .map(|&part| part.checked_sub(1).map(|part| part as u32))
                        .collect(),
                ),
                4 => {
                    name = letters(values);
                    continue;
                }
                6 => {
                    let (&number, letters_of) = values.split_first().ok_or(Malformed)?;
                    let kind = letters(letters_of);
                    if let Some(bit) = self.wanted_kinds.iter().position(|wanted| *wanted == kind) {
                        self.kinds.insert(number, 1 << bit);
                    }
                    continue;
                }
                10 => {
                    let nodes = values.iter().map(|&node| node as u32).collect();
                    self.module.named.insert(core::mem::take(&mut name), nodes);
                    continue;
                }
                35 => {
                    self.texts(record)?;
                    continue;
                }
                11 | 36 | 38 | 39 | 46 => continue,
                _ => Metadata::Other,
            };
            self.module.metadata.push(node);
        }
        Ok(())
    }

    /// The texts newer compilers put into one record: their lengths in bits of their own, then
    /// all letters.
    fn texts(&mut self, record: &Record<'_>) -> Result<(), Malformed> {
        let [count, letters_at] = record.values[..] else {
            return Err(Malformed);
        };
        let letters_at = usize::try_from(letters_at).map_err(|_| Malformed)?;
        let lengths = record.blob.get(..letters_at).ok_or(Malformed)?;
        let mut letters = &record.blob[letters_at..];
        let mut bit = 0;
        let mut next = || {
            let mut length = 0usize;
            let mut shift = 0;
            loop {
                let mut part = 0;
                for place in 0..6 {
                    let byte = lengths.get(bit / 8).ok_or(Malformed)?;
                    part |= usize::from(byte >> (bit % 8) & 1) << place;
                    bit += 1;
                }
                length |= (part & 31) << shift;
                shift += 5;
                match part & 32 {
                    0 => return Ok(length),
                    _ if shift > 30 => return Err(Malformed),
                    _ => {}
                }
            }
        };
        for _ in 0..count {
            let (text, rest) = letters.split_at_checked(next()?).ok_or(Malformed)?;
            letters = rest;
            let text = String::from_utf8_lossy(text).into_owned();
            self.module.metadata.push(Metadata::Text(text));
        }
        Ok(())
    }
}

fn constants(module: &Module, inner: &Block<'_>) -> Result<Vec<(u32, Constant)>, Malformed> {
    let mut of = 0;
    let mut found = Vec::new();
    for record in inner.records() {
        let values = &record.values;
        let at = |index: usize| values.get(index).copied().ok_or(Malformed);
        let constant = match record.code {
            1 => {
                of = small(at(0)?)?;
                continue;
            }
            2 => Constant::Null,
            3 | 26 => Constant::Undefined,
            4 => Constant::Bits(signed(at(0)?) as u64),
            6 => Constant::Bits(at(0)?),
            7 => Constant::Parts(
                values
                    .iter()
                    .map(|&part| small(part))
                    .collect::<Result<_, _>>()?,
            ),
            8 | 22 => Constant::Data(values.clone()),
            9 => {
                let mut letters = values.clone();
                letters.push(0);
                Constant::Data(letters)
            }
            11 => Constant::Cast {
                operation: small(at(0)?)?,
                value: small(at(2)?)?,
            },
            12 | 20 => {
                let is_explicit = values.len() % 2 == 1;
                let pairs = &values[usize::from(is_explicit)..];
                let mut operands = Vec::new();
                for pair in pairs.chunks_exact(2) {
                    operands.push(small(pair[1])?);
                }
                let (&pointer, indices) = operands.split_first().ok_or(Malformed)?;
                let base = match is_explicit {
                    true => small(values[0])?,
                    false => match module.of(small(pairs[0])?) {
                        Some(&Type::Pointer { to: Some(to), .. }) => to,
                        _ => return Err(Malformed),
                    },
                };
                Constant::Element {
                    base,
                    pointer,
                    indices: indices.to_vec(),
                }
            }
            _ => Constant::Other,
        };
        found.push((of, constant));
    }
    Ok(found)
}

/// Reads the operands of one record of a function.
struct Operands<'a> {
    module: &'a Module,
    values: &'a [u64],
    /// The number the next value gets: operands count back from it.
    next: u32,
    given: &'a [Given],
    first_own: u32,
}

impl Operands<'_> {
    fn number(&mut self) -> Result<u64, Malformed> {
        let (&first, rest) = self.values.split_first().ok_or(Malformed)?;
        self.values = rest;
        Ok(first)
    }

    fn small(&mut self) -> Result<u32, Malformed> {
        self.number().and_then(small)
    }

    fn value(&mut self) -> Result<u32, Malformed> {
        let back = self.number()? as u32;
        Ok(self.next.wrapping_sub(back))
    }

    /// A value, and its type: one that comes later brings it along.
    fn typed(&mut self) -> Result<(u32, Given), Malformed> {
        let value = self.value()?;
        if value >= self.next {
            return Ok((value, Given::Type(self.small()?)));
        }
        Ok((value, self.type_of(value)))
    }

    fn type_of(&self, value: u32) -> Given {
        match value.checked_sub(self.first_own) {
            Some(own) => self
                .given
                .get(own as usize)
                .copied()
                .unwrap_or(Given::Nothing),
            None => match self.module.globals.get(value as usize) {
                Some(Global::Constant { of, .. }) => Given::Type(*of),
                Some(_) => Given::Pointer,
                None => Given::Nothing,
            },
        }
    }
}

type Body = (Vec<(u32, Constant)>, Vec<Vec<Step>>);

fn read_body(
    module: &Module,
    function: usize,
    body: &Block<'_>,
    kinds: &BTreeMap<u64, u32>,
) -> Result<Body, Malformed> {
    let first_own = crate::ir::number(module.globals.len());
    let parameters = &module.functions[function].parameters;
    let mut given: Vec<Given> = parameters.iter().map(|&of| Given::Type(of)).collect();
    let mut own = Vec::new();
    for inner in body.blocks(block::CONSTANTS) {
        own.extend(constants(module, inner)?);
    }
    given.extend(own.iter().map(|&(of, _)| Given::Type(of)));
    let mut marked: BTreeMap<u64, u32> = BTreeMap::new();
    for record in body.blocks(block::ATTACHMENTS).flat_map(Block::records) {
        if record.values.len() % 2 == 0 {
            continue;
        }
        for pair in record.values[1..].chunks_exact(2) {
            if let Some(bit) = kinds.get(&pair[0]) {
                *marked.entry(record.values[0]).or_default() |= bit;
            }
        }
    }
    let mut count = 0;
    let mut blocks = Vec::new();
    let mut open: Vec<Step> = Vec::new();
    let mut place = 0;
    for record in body.records() {
        if record.code == 1 {
            count = *record.values.first().ok_or(Malformed)? as usize;
            continue;
        }
        if matches!(record.code, 33 | 35 | 55 | 60) {
            continue;
        }
        let operands = Operands {
            module,
            values: &record.values,
            next: first_own + crate::ir::number(given.len()),
            given: &given,
            first_own,
        };
        let (instruction, result, fast) = instruction(record.code, operands)?;
        let ends = instruction.is_terminator();
        open.push(Step {
            instruction,
            result: (result != Given::Nothing).then(|| first_own + crate::ir::number(given.len())),
            of: match result {
                Given::Type(of) => Some(of),
                _ => None,
            },
            marks: Marks {
                kinds: marked.get(&place).copied().unwrap_or(0),
                fast,
            },
        });
        place += 1;
        if result != Given::Nothing {
            given.push(result);
        }
        if ends {
            blocks.push(core::mem::take(&mut open));
        }
    }
    if blocks.is_empty() || blocks.len() != count || !open.is_empty() {
        return Err(Malformed);
    }
    let is_there = |block: &usize| *block < count;
    let are_there = blocks.iter().flatten().all(|step| match &step.instruction {
        Instruction::Jump(to) => is_there(to),
        Instruction::Branch { yes, no, .. } => is_there(yes) && is_there(no),
        Instruction::Switch { cases, default, .. } => {
            is_there(default) && cases.iter().all(|(_, to)| is_there(to))
        }
        _ => true,
    });
    match are_there {
        true => Ok((own, blocks)),
        false => Err(Malformed),
    }
}

/// The cells a path into an aggregate names, and the type there.
fn path(
    module: &Module,
    given: Given,
    indices: &[u64],
) -> Result<(Given, usize, usize), Malformed> {
    let mut of = match given {
        Given::Type(of) => of,
        Given::Exchanged(of) => {
            return match indices {
                [0] => Ok((Given::Type(of), 0, 1)),
                [1] => Ok((Given::Truth, 1, 1)),
                _ => Err(Malformed),
            };
        }
        _ => return Err(Malformed),
    };
    let mut first = 0;
    for &index in indices {
        let (part, before) = module.part(of, small(index)?)?;
        of = part;
        first += before;
    }
    Ok((Given::Type(of), first, module.cells(of)?))
}

fn binary(number: u32) -> Option<BinaryOperation> {
    Some(match number {
        0 => BinaryOperation::Add,
        1 => BinaryOperation::Subtract,
        2 => BinaryOperation::Multiply,
        3 => BinaryOperation::DivideUnsigned,
        4 => BinaryOperation::DivideSigned,
        5 => BinaryOperation::RemainderUnsigned,
        6 => BinaryOperation::RemainderSigned,
        7 => BinaryOperation::ShiftLeft,
        8 => BinaryOperation::ShiftRight,
        9 => BinaryOperation::ShiftRightSigned,
        10 => BinaryOperation::And,
        11 => BinaryOperation::Or,
        12 => BinaryOperation::Xor,
        _ => return None,
    })
}

/// The instruction of one record, the type it gives and the freedoms of its floats.
fn instruction(
    code: u32,
    mut operands: Operands<'_>,
) -> Result<(Instruction, Given, u32), Malformed> {
    let module = operands.module;
    let element_of = |given: Given| match given {
        Given::Type(of) => match module.of(of) {
            Some(Type::Vector { element, .. }) => Given::Type(*element),
            _ => Given::Nothing,
        },
        Given::Vector { element } => Given::Type(element),
        _ => Given::Truth,
    };
    let is_float = |given: Given| {
        let mut of = given;
        if let Given::Type(whole) = given
            && let Some(Type::Vector { element, .. }) = module.of(whole)
        {
            of = Given::Type(*element);
        }
        matches!(of, Given::Type(of) if matches!(module.of(of), Some(Type::Float(_))))
    };
    let mut fast = 0;
    let (instruction, given) = match code {
        2 => {
            let (a, given) = operands.typed()?;
            let b = operands.value()?;
            let operation = binary(operands.small()?).ok_or(Malformed)?;
            let flags = operands.number().unwrap_or(0) as u32;
            let is_float = is_float(given);
            if is_float {
                fast = flags;
            }
            (
                Instruction::Binary {
                    operation,
                    a,
                    b,
                    is_float,
                },
                given,
            )
        }
        56 => {
            let (value, given) = operands.typed()?;
            (Instruction::Negate(value), given)
        }
        3 => {
            let (value, _) = operands.typed()?;
            let to = operands.small()?;
            let operation = operands.small()?;
            (
                Instruction::Cast {
                    operation,
                    value,
                    to,
                },
                Given::Type(to),
            )
        }
        43 => {
            operands.number()?;
            let base = operands.small()?;
            let (pointer, _) = operands.typed()?;
            let mut indices = Vec::new();
            while !operands.values.is_empty() {
                indices.push(operands.typed()?.0);
            }
            (
                Instruction::Element {
                    base,
                    pointer,
                    indices,
                },
                Given::Pointer,
            )
        }
        29 => {
            let (a, given) = operands.typed()?;
            let b = operands.value()?;
            let (condition, _) = operands.typed()?;
            (Instruction::Select { condition, a, b }, given)
        }
        6 => {
            let (vector, given) = operands.typed()?;
            let (index, _) = operands.typed()?;
            (
                Instruction::ExtractElement { vector, index },
                element_of(given),
            )
        }
        7 => {
            let (vector, given) = operands.typed()?;
            let element = operands.value()?;
            let (index, _) = operands.typed()?;
            (
                Instruction::InsertElement {
                    vector,
                    element,
                    index,
                },
                given,
            )
        }
        8 => {
            let (a, given) = operands.typed()?;
            let b = operands.value()?;
            let (mask, _) = operands.typed()?;
            let shuffled = match element_of(given) {
                Given::Type(element) => Given::Vector { element },
                other => other,
            };
            (Instruction::Shuffle { a, b, mask }, shuffled)
        }
        9 | 28 => {
            let (a, _) = operands.typed()?;
            let b = operands.value()?;
            let predicate = operands.small()?;
            fast = operands.number().unwrap_or(0) as u32;
            (Instruction::Compare { predicate, a, b }, Given::Truth)
        }
        26 => {
            let (value, given) = operands.typed()?;
            let (part, first, count) = path(module, given, operands.values)?;
            (
                Instruction::ExtractValue {
                    value,
                    first,
                    count,
                },
                part,
            )
        }
        27 => {
            let (into, given) = operands.typed()?;
            let (value, _) = operands.typed()?;
            let (_, first, _) = path(module, given, operands.values)?;
            (Instruction::InsertValue { into, value, first }, given)
        }
        16 => {
            let of = operands.small()?;
            let mut sources = Vec::new();
            for pair in operands.values.chunks_exact(2) {
                let back = signed(pair[0]) as u32;
                sources.push((operands.next.wrapping_sub(back), pair[1] as usize));
            }
            (Instruction::Phi { of, sources }, Given::Type(of))
        }
        19 => {
            const IS_EXPLICIT: u64 = 1 << 6;
            let mut of = operands.small()?;
            operands.number()?;
            operands.number()?;
            if operands.number()? & IS_EXPLICIT == 0 {
                of = match module.of(of) {
                    Some(&Type::Pointer { to: Some(to), .. }) => to,
                    _ => return Err(Malformed),
                };
            }
            (Instruction::Allocate { of }, Given::Pointer)
        }
        20 | 41 => {
            let (pointer, _) = operands.typed()?;
            let of = operands.small()?;
            (Instruction::Load { of, pointer }, Given::Type(of))
        }
        44 | 45 => {
            let (pointer, _) = operands.typed()?;
            let (value, _) = operands.typed()?;
            (Instruction::Store { pointer, value }, Given::Nothing)
        }
        38 | 59 => {
            let (pointer, _) = operands.typed()?;
            let (value, given) = match code {
                38 => {
                    let value = operands.value()?;
                    (value, operands.type_of(value))
                }
                _ => operands.typed()?,
            };
            let operation = operands.small()?;
            (
                Instruction::Modify {
                    operation,
                    pointer,
                    value,
                },
                given,
            )
        }
        46 => {
            let (pointer, _) = operands.typed()?;
            let (compare, given) = operands.typed()?;
            let new = operands.value()?;
            let Given::Type(of) = given else {
                return Err(Malformed);
            };
            (
                Instruction::CompareExchange {
                    pointer,
                    compare,
                    new,
                },
                Given::Exchanged(of),
            )
        }
        36 => (Instruction::Fence, Given::Nothing),
        58 => {
            let (value, given) = operands.typed()?;
            (Instruction::Copy(value), given)
        }
        34 => {
            const HAS_FAST: u64 = 1 << 17;
            const IS_EXPLICIT: u64 = 1 << 15;
            operands.number()?;
            let convention = operands.number()?;
            if convention & HAS_FAST != 0 {
                fast = operands.number()? as u32;
            }
            let explicit = match convention & IS_EXPLICIT {
                0 => None,
                _ => Some(operands.small()?),
            };
            let (function, _) = operands.typed()?;
            let called = match module.globals.get(function as usize) {
                Some(&Global::Function(place)) => module.functions.get(place),
                _ => None,
            };
            let (result, parameters) = match explicit.and_then(|of| module.of(of)) {
                Some(Type::Function { result, parameters }) => (*result, parameters.len()),
                _ => {
                    let called = called.ok_or(Malformed)?;
                    (called.result, called.parameters.len())
                }
            };
            let mut arguments = Vec::with_capacity(parameters);
            for _ in 0..parameters {
                arguments.push(operands.value()?);
            }
            let given = match module.of(result) {
                Some(Type::Void) => Given::Nothing,
                _ => Given::Type(result),
            };
            (
                Instruction::Call {
                    function,
                    arguments,
                    result,
                },
                given,
            )
        }
        10 => {
            let value = match operands.values.is_empty() {
                true => None,
                false => Some(operands.typed()?.0),
            };
            (Instruction::Return(value), Given::Nothing)
        }
        11 => {
            let yes = operands.number()? as usize;
            let jump = match operands.values.is_empty() {
                true => Instruction::Jump(yes),
                false => {
                    let no = operands.number()? as usize;
                    Instruction::Branch {
                        condition: operands.value()?,
                        yes,
                        no,
                    }
                }
            };
            (jump, Given::Nothing)
        }
        12 => {
            operands.number()?;
            let value = operands.value()?;
            let default = operands.number()? as usize;
            let mut cases = Vec::new();
            for pair in operands.values.chunks_exact(2) {
                cases.push((small(pair[0])?, pair[1] as usize));
            }
            (
                Instruction::Switch {
                    value,
                    cases,
                    default,
                },
                Given::Nothing,
            )
        }
        15 => (Instruction::Unreachable, Given::Nothing),
        _ => return Err(Malformed),
    };
    Ok((instruction, given, fast))
}
