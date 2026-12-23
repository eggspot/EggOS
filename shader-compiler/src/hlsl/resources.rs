//! What a shader is given from outside: constants, textures, buffers and samplers, the
//! registers they are in, and what the program can ask about them.

use super::types::sampled;
use crate::dxso::state::{FLOAT_CONSTANTS, INTEGER_CONSTANTS, TRUTH_CONSTANTS};
use crate::ir::{BindingClass, Dimension};
use crate::source::assemble::Id;
use crate::source::compile::{Compiler, Symbol};
use crate::source::tree::{BlockSyntax, Declaration, Declarator, Item, Name, Register};
use crate::source::types::{
    BufferKind, ImageDimension, ImageType, Layout, Marks, Member, Rule, Scalar, Type,
};
use crate::source::value::{Held, Operand, Pointer, code};
use crate::source::{Place, Result, fault};
use crate::spirv::numbers::{class, decoration};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec::Vec;

/// The buffers of what is declared outside of one: the globals, and the entry point's own.
pub(super) const GLOBALS: usize = 0;
pub(super) const PARAMETERS: usize = 1;

const REGISTER_BYTES: u32 = 16;
const MOST_FLOAT_REGISTERS: u32 = 256;
const SMALL_REGISTERS: u32 = 16;
/// The registers an array of unknown length takes.
const OPEN_COUNT: u32 = 1 << 20;

/// A constant buffer, or a `tbuffer`.
#[derive(Debug)]
pub(super) struct Block {
    name: Name,
    id: Id,
    is_texture: bool,
    register: Option<Register>,
    members: Vec<Member>,
    values: Vec<Option<Rc<[u64]>>>,
    /// How many globals came before it.
    order: usize,
}

/// Where a global is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Home {
    Member { block: usize, member: usize },
    Resource { letter: u8 },
    Integer,
    Truth,
}

/// Something a shader is given from outside.
#[derive(Debug)]
pub(super) struct Global {
    name: Name,
    of: Type,
    id: Id,
    home: Home,
    register: Option<Register>,
    /// The hidden counter beside a view.
    counter: Option<Id>,
    /// What a sampler of Direct3D 9 reads, found where it is used.
    dimension: Option<ImageDimension>,
}

/// A texture read with a sampler for Direct3D 9, where the two are one.
#[derive(Debug)]
pub(super) struct Pair {
    texture: Id,
    sampler: Id,
    id: Id,
    of: ImageType,
}

/// One constant of a buffer.
#[derive(Debug, Clone)]
pub struct Variable {
    pub name: Rc<str>,
    pub of: Type,
    pub layout: Layout,
    pub offset: u32,
    pub bytes: u32,
    pub is_used: bool,
    /// The bits of the value the source gives it.
    pub value: Option<Rc<[u64]>>,
}

/// A constant buffer the shader uses.
#[derive(Debug, Clone)]
pub struct ConstantBuffer {
    pub name: Rc<str>,
    pub is_texture: bool,
    pub bytes: u32,
    pub variables: Vec<Variable>,
}

/// A binding the shader uses.
#[derive(Debug, Clone)]
pub struct Bound {
    pub name: Rc<str>,
    pub class: BindingClass,
    pub space: u32,
    pub register: u32,
    /// 0 for an array without an end.
    pub count: u32,
    /// What it is; `None` for a constant buffer's block.
    pub of: Option<Type>,
}

/// Which of Direct3D 9's constants one is among.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterSet {
    Truth,
    Integer,
    Float,
    Sampler,
}

/// A constant or a sampler of a Direct3D 9 shader.
#[derive(Debug, Clone)]
pub struct StateConstant {
    pub name: Rc<str>,
    pub set: RegisterSet,
    pub register: u32,
    pub count: u32,
    pub of: Type,
    pub value: Option<Rc<[u64]>>,
}

/// What is known once the whole shader is written.
#[derive(Debug, Default)]
pub(super) struct Settled {
    pub buffers: Vec<ConstantBuffer>,
    pub bindings: Vec<Bound>,
    pub constants: Vec<StateConstant>,
    /// The samplers that have to compare and didn't.
    pub shadows: Vec<usize>,
}

fn layout(is_old: bool) -> Layout {
    Layout {
        rule: match is_old {
            true => Rule::Registers,
            false => Rule::Constants,
        },
        is_interleaved: true,
    }
}

fn new_block(
    compiler: &mut Compiler<'_>,
    name: &Name,
    is_texture: bool,
    register: Option<Register>,
) -> usize {
    let class = match is_texture {
        true => class::STORAGE_BUFFER,
        false => class::UNIFORM,
    };
    let layout = layout(compiler.hlsl.is_old);
    let id = compiler
        .module
        .variable(class, Type::Void, Some(layout), None);
    if is_texture {
        compiler.classes.insert(id, BindingClass::Sampled);
    }
    let order = compiler.hlsl.globals.len();
    compiler.hlsl.blocks.push(Block {
        name: name.clone(),
        id,
        is_texture,
        register,
        members: Vec::new(),
        values: Vec::new(),
        order,
    });
    compiler.hlsl.blocks.len() - 1
}

/// Makes the buffers of what is declared outside of one.
pub(super) fn start(compiler: &mut Compiler<'_>) {
    for name in ["$Globals", "$Params"] {
        new_block(compiler, &Rc::from(name), false, None);
    }
}

pub(super) fn item(compiler: &mut Compiler<'_>, item: &Item) -> Result<()> {
    match item {
        Item::Function(syntax) => compiler.declare_function(syntax),
        Item::Alias(of, name) => {
            let of = compiler.resolve(of)?;
            let of = compiler.arrayed(of, &name.dimensions)?;
            compiler.define(&name.name, Symbol::Type(of));
            Ok(())
        }
        Item::MatrixOrder { by_rows } => {
            compiler.hlsl.by_rows = *by_rows;
            Ok(())
        }
        Item::Block(syntax) => block(compiler, syntax),
        Item::Declare(declaration) => declare(compiler, declaration, GLOBALS),
        Item::Qualify(..) => Ok(()),
    }
}

fn block(compiler: &mut Compiler<'_>, syntax: &BlockSyntax) -> Result<()> {
    let block = match compiler.hlsl.is_old {
        true => GLOBALS,
        false => {
            let is_texture = syntax.qualifiers.has("tbuffer");
            new_block(compiler, &syntax.name, is_texture, syntax.register)
        }
    };
    for declaration in &syntax.members {
        declare(compiler, declaration, block)?;
    }
    Ok(())
}

fn declare(compiler: &mut Compiler<'_>, declaration: &Declaration, block: usize) -> Result<()> {
    let qualifiers = &declaration.qualifiers;
    if qualifiers.has("static") {
        return compiler.before_all(|compiler| compiler.declare_variables(declaration, true));
    }
    let base = compiler.resolve(&declaration.of)?;
    for name in &declaration.names {
        let of = compiler.arrayed(base.clone(), &name.dimensions)?;
        if qualifiers.has("groupshared") {
            let id = compiler
                .module
                .variable(class::WORKGROUP, of.clone(), None, None);
            compiler.define(&name.name, Symbol::Operand(Operand::place(of, id)));
            continue;
        }
        let marks = compiler.marks(qualifiers, Some(name))?;
        let operand = given(compiler, name, of, marks, block)?;
        compiler.define(&name.name, Symbol::Operand(operand));
    }
    Ok(())
}

/// The operand of something given from outside; constants go into `block`.
pub(super) fn given(
    compiler: &mut Compiler<'_>,
    name: &Declarator,
    of: Type,
    marks: Marks,
    block: usize,
) -> Result<Operand> {
    if of.has_objects() {
        return resources(compiler, &name.name, of, &marks, name.register, name.place);
    }
    match of.innermost() {
        Type::Text => {
            return Ok(Operand {
                of: Type::Text,
                held: Held::Text(name.name.clone()),
            });
        }
        Type::Void => return fault(name.place, "a variable can't be void"),
        _ => {}
    }
    constant(compiler, name, of, marks, block)
}

/// The resources of a type, each by its own name when a struct holds them.
fn resources(
    compiler: &mut Compiler<'_>,
    name: &Name,
    of: Type,
    marks: &Marks,
    register: Option<Register>,
    place: Place,
) -> Result<Operand> {
    let Type::Struct(inner) = of.innermost().clone() else {
        return resource(compiler, name, of, marks, register, place);
    };
    let mut parts = Vec::with_capacity(inner.members.len());
    for member in &inner.members {
        let own: Name = Rc::from(alloc::format!("{name}.{}", member.name));
        let whole = of.around(member.of.clone());
        parts.push(match whole.has_objects() {
            true => resources(compiler, &own, whole, &member.marks, None, place)?,
            false => {
                let marks = Marks {
                    offset: None,
                    ..member.marks.clone()
                };
                buffer_member(compiler, &own, whole, marks, GLOBALS, None, None)
            }
        });
    }
    Ok(Operand {
        of,
        held: Held::Parts(parts),
    })
}

/// The class a resource's variable has, the letter of its register, and its binding's class
/// where the variable doesn't say.
fn kind_of(of: &Type) -> Option<(u32, u8, Option<BindingClass>)> {
    Some(match of.innermost() {
        Type::Image(image) if image.has_sampler => (class::UNIFORM_CONSTANT, b's', None),
        Type::Image(image) if image.is_storage => (class::UNIFORM_CONSTANT, b'u', None),
        Type::Image(_) => (class::UNIFORM_CONSTANT, b't', None),
        Type::Sampler { .. } => (class::UNIFORM_CONSTANT, b's', None),
        Type::Buffer(buffer) => match buffer.kind {
            BufferKind::Constants => (class::UNIFORM, b'b', None),
            _ if buffer.is_writable => (class::STORAGE_BUFFER, b'u', None),
            _ => (class::STORAGE_BUFFER, b't', Some(BindingClass::Sampled)),
        },
        _ => return None,
    })
}

fn resource(
    compiler: &mut Compiler<'_>,
    name: &Name,
    of: Type,
    marks: &Marks,
    register: Option<Register>,
    place: Place,
) -> Result<Operand> {
    let Some((class, letter, binding)) = kind_of(&of) else {
        let text = alloc::format!("'{}' can't be given from outside", of.said());
        return fault(place, text);
    };
    let id = compiler.module.variable(class, of.clone(), None, None);
    if let Some(binding) = binding {
        compiler.classes.insert(id, binding);
    }
    if marks.has("globallycoherent") {
        compiler.module.decorate(id, decoration::COHERENT, &[]);
    }
    let index = compiler.hlsl.globals.len();
    compiler.hlsl.owners.insert(id, index);
    compiler.hlsl.globals.push(Global {
        name: name.clone(),
        of: of.clone(),
        id,
        home: Home::Resource { letter },
        register: register.filter(|register| register.letter == letter),
        counter: None,
        dimension: None,
    });
    Ok(Operand::place(of, id))
}

fn constant(
    compiler: &mut Compiler<'_>,
    name: &Declarator,
    mut of: Type,
    mut marks: Marks,
    block: usize,
) -> Result<Operand> {
    let value = compiler.before_all(|compiler| compiler.initial(name, &mut of))?;
    if of.count().is_none() {
        return fault(name.place, "a constant's size has to be known");
    }
    let known = value.as_ref().and_then(Operand::known).cloned();
    let old = name.register.filter(|_| compiler.hlsl.is_old);
    if let (Some(register), Some(numeric)) = (old, of.numeric())
        && matches!(register.letter, b'b' | b'i')
        && numeric.count() <= 4
        && !numeric.is_matrix()
    {
        return small_constant(compiler, &name.name, of, register, name.place);
    }
    let register = name.register.filter(|register| register.letter == b'c');
    if let Some(register) = register.filter(|_| block == GLOBALS || block == PARAMETERS) {
        marks.offset = Some(REGISTER_BYTES * register.number + 4 * register.component);
    }
    let is_settled = marks.has("const") && known.is_some();
    let operand = buffer_member(compiler, &name.name, of, marks, block, register, known);
    match value {
        Some(value) if is_settled => Ok(compiler.constant_operand(&value)),
        _ => Ok(operand),
    }
}

fn buffer_member(
    compiler: &mut Compiler<'_>,
    name: &Name,
    of: Type,
    marks: Marks,
    block: usize,
    register: Option<Register>,
    value: Option<Rc<[u64]>>,
) -> Operand {
    let layout = layout(compiler.hlsl.is_old).marked(&marks);
    let own = &mut compiler.hlsl.blocks[block];
    let (whole, member) = (own.id, own.members.len());
    own.members.push(Member {
        name: name.clone(),
        of: of.clone(),
        marks,
    });
    own.values.push(value);
    let step = compiler.module.number(crate::ir::number(member));
    let chained = compiler.before_all(|compiler| Ok(compiler.chain(whole, &[step])));
    let id = chained.unwrap_or(whole);
    let index = compiler.hlsl.globals.len();
    compiler.hlsl.owners.insert(id, index);
    compiler.hlsl.globals.push(Global {
        name: name.clone(),
        of: of.clone(),
        id,
        home: Home::Member { block, member },
        register,
        counter: None,
        dimension: None,
    });
    Operand {
        of,
        held: Held::Place(Pointer {
            layout: Some(layout),
            is_fixed: true,
            ..Pointer::new(id)
        }),
    }
}

/// Decorates a variable with where it is bound.
fn bind(compiler: &mut Compiler<'_>, id: Id, space: u32, number: u32) {
    let numbers = [
        (decoration::DESCRIPTOR_SET, space),
        (decoration::BINDING, number),
    ];
    for (kind, number) in numbers {
        compiler.module.decorate(id, kind, &[number]);
    }
}

/// One of Direct3D 9's integer or truth constants.
fn small_constant(
    compiler: &mut Compiler<'_>,
    name: &Name,
    of: Type,
    register: Register,
    place: Place,
) -> Result<Operand> {
    let is_truth = register.letter == b'b';
    if register.number >= SMALL_REGISTERS {
        return fault(place, "there is no such register");
    }
    let index = compiler.hlsl.globals.len();
    let buffer = match is_truth {
        true => compiler.hlsl.truths,
        false => compiler.hlsl.integers,
    };
    let layout = layout(false);
    let four = Type::vector(Scalar::Int, 4);
    let buffer = match buffer {
        Some(buffer) => buffer,
        None => {
            let values = match is_truth {
                true => Type::scalar(Scalar::Uint),
                false => Type::array(four.clone(), Some(SMALL_REGISTERS)),
            };
            let member = Member {
                name: Rc::from("values"),
                of: values,
                marks: Marks::default(),
            };
            let of = compiler.new_struct(Rc::from("registers"), alloc::vec![member], Vec::new());
            let id = compiler
                .module
                .variable(class::UNIFORM, of, Some(layout), None);
            let (own, number) = match is_truth {
                true => (&mut compiler.hlsl.truths, TRUTH_CONSTANTS),
                false => (&mut compiler.hlsl.integers, INTEGER_CONSTANTS),
            };
            *own = Some(id);
            bind(compiler, id, 0, number);
            id
        }
    };
    let value = compiler.before_all(|compiler| {
        let first = compiler.module.number(0);
        let number = compiler.number(register.number);
        let word = Type::scalar(Scalar::Uint);
        let raw = match is_truth {
            true => {
                let at = compiler.chain(buffer, &[first]);
                let words = compiler.emitted(code::LOAD, word, &[at]);
                let shifted = compiler.binary(">>", &words, &number, place)?;
                let one = compiler.number(1);
                compiler.binary("&", &shifted, &one, place)?
            }
            false => {
                let at = compiler.chain(buffer, &[first, number.id()]);
                compiler.emitted(code::LOAD, four, &[at])
            }
        };
        compiler.cast(&raw, &of, place)
    })?;
    compiler.hlsl.globals.push(Global {
        name: name.clone(),
        of,
        id: buffer,
        home: match is_truth {
            true => Home::Truth,
            false => Home::Integer,
        },
        register: Some(register),
        counter: None,
        dimension: None,
    });
    compiler.hlsl.uses.insert((0, index));
    Ok(value)
}

impl Compiler<'_> {
    /// The variable an element of nested arrays is in, and the indices to it.
    pub(super) fn root(&self, mut id: Id) -> (Id, Vec<Id>) {
        let mut steps = Vec::new();
        while let Some(&(whole, index, _)) = self.hlsl.parts.get(&id) {
            steps.push(index);
            id = whole;
        }
        steps.reverse();
        (id, steps)
    }

    fn global_of(&self, id: Id) -> Option<usize> {
        let (root, _) = self.root(id);
        self.hlsl.owners.get(&root).copied()
    }

    /// The pointer to the hidden counter of a view.
    pub(super) fn counter_of(&mut self, view: &Operand, place: Place) -> Result<Id> {
        let (root, mut steps) = self.root(view.id());
        let Some(&global) = self.hlsl.owners.get(&root) else {
            return fault(place, "this view's counter isn't known here");
        };
        let counter = match self.hlsl.globals[global].counter {
            Some(counter) => counter,
            None => {
                let of = self.hlsl.globals[global]
                    .of
                    .around(Type::scalar(Scalar::Uint));
                let layout = Layout {
                    rule: Rule::Tight,
                    is_interleaved: true,
                };
                let id = self
                    .module
                    .variable(class::STORAGE_BUFFER, of, Some(layout), None);
                self.classes.insert(id, BindingClass::Counter);
                self.hlsl.globals[global].counter = Some(id);
                id
            }
        };
        steps.push(self.module.number(0));
        Ok(self.chain(counter, &steps))
    }

    /// Settles what a sampler of Direct3D 9 reads; whether it compares.
    pub(super) fn sample_with(
        &mut self,
        sampler: &Operand,
        dimension: ImageDimension,
        place: Place,
    ) -> Result<bool> {
        let Some(global) = self.global_of(sampler.id()) else {
            return fault(place, "this sampler isn't known here");
        };
        let known = &mut self.hlsl.globals[global].dimension;
        if known.is_some_and(|known| known != dimension) {
            return fault(place, "a sampler reads textures of one kind");
        }
        *known = Some(dimension);
        Ok(self.hlsl.shadows.contains(&global))
    }

    /// The combined image of a texture and a sampler, for Direct3D 9.
    pub(super) fn paired(
        &mut self,
        texture: &Operand,
        of: ImageType,
        sampler: &Operand,
        place: Place,
    ) -> Result<Id> {
        let key = (texture.id(), sampler.id());
        let is_plain = [key.0, key.1].map(|id| self.hlsl.owners.contains_key(&id)) == [true, true];
        if !is_plain {
            return fault(place, "a texture and its sampler can't be in arrays here");
        }
        let before = self
            .hlsl
            .pairs
            .iter()
            .find(|pair| (pair.texture, pair.sampler) == key);
        if let Some(pair) = before {
            return Ok(pair.id);
        }
        let of = super::combined(of);
        let id = self
            .module
            .variable(class::UNIFORM_CONSTANT, Type::Image(of), None, None);
        self.hlsl.pairs.push(Pair {
            texture: key.0,
            sampler: key.1,
            id,
            of,
        });
        Ok(id)
    }
}

/// The numbers of a kind of register given out so far.
#[derive(Debug, Default)]
struct Taken(Vec<(u32, u32)>);

impl Taken {
    fn take(&mut self, first: u32, count: u32) {
        self.0.push((first, first.saturating_add(count)));
    }

    /// The lowest `count` numbers in a row that are free.
    fn give(&mut self, count: u32) -> u32 {
        let mut first = 0u32;
        while let Some(&(_, end)) = self
            .0
            .iter()
            .find(|&&(start, end)| first < end && start < first.saturating_add(count))
        {
            first = end;
        }
        self.take(first, count);
        first
    }
}

/// How many registers an array of resources takes.
fn count_of(of: &Type) -> u32 {
    match of {
        Type::Array(element, length) => count_of(element).saturating_mul(length.unwrap_or(0)),
        _ => 1,
    }
}

/// Gives every used constant and resource its register, and writes down where they are.
pub(super) fn settle(compiler: &mut Compiler<'_>) -> Result<Settled> {
    let reached = compiler.glsl.reached();
    let used: BTreeSet<usize> = compiler
        .hlsl
        .uses
        .iter()
        .filter(|(function, _)| reached.contains(function))
        .map(|&(_, global)| global)
        .collect();
    let mut settled = Settled::default();
    match compiler.hlsl.is_old {
        true => settle_old(compiler, &used, &mut settled)?,
        false => settle_new(compiler, &used, &mut settled),
    }
    Ok(settled)
}

/// The struct of a block, or one of a single number for a block nothing is in.
fn write_block(compiler: &mut Compiler<'_>, block: usize, mut members: Vec<Member>) -> Type {
    if members.is_empty() {
        members.push(Member {
            name: Rc::from("unused"),
            of: Type::scalar(Scalar::Uint),
            marks: Marks::default(),
        });
    }
    let own = &compiler.hlsl.blocks[block];
    let (name, id) = (own.name.clone(), own.id);
    let of = compiler.new_struct(name, members, Vec::new());
    compiler.module.retype(id, of.clone());
    of
}

/// Puts the constants that name no register after those that do.
fn order_members(members: &mut [Member], layout: Layout) {
    let end_of = |member: &Member, start: u32| {
        start.saturating_add(layout.marked(&member.marks).extent(&member.of).bytes)
    };
    let named = members
        .iter()
        .filter_map(|member| Some(end_of(member, member.marks.offset?)))
        .max();
    let Some(mut end) = named else {
        return;
    };
    for member in members.iter_mut() {
        if member.marks.offset.is_none() {
            let start = layout.marked(&member.marks).place(&member.of, end);
            end = end_of(member, start);
            member.marks.offset = Some(start);
        }
    }
}

/// Something that waits for its register.
struct Waiting {
    order: usize,
    letter: u8,
    count: u32,
    register: Option<Register>,
    ids: Vec<Id>,
    bound: Bound,
}

fn settle_new(compiler: &mut Compiler<'_>, used: &BTreeSet<usize>, settled: &mut Settled) {
    for global in &mut compiler.hlsl.globals {
        if let (Type::Sampler { .. }, Some(dimension)) = (global.of.innermost(), global.dimension) {
            global.of = global.of.around(Type::Image(sampled(dimension)));
            compiler.module.retype(global.id, global.of.clone());
        }
    }
    let mut waiting = Vec::new();
    let mut used_members: BTreeSet<(usize, usize)> = BTreeSet::new();
    for &index in used {
        let global = &compiler.hlsl.globals[index];
        match global.home {
            Home::Member { block, member } => {
                used_members.insert((block, member));
            }
            Home::Resource { letter } => {
                let count = count_of(&global.of);
                let inner = global.of.innermost();
                waiting.push(Waiting {
                    order: index,
                    letter,
                    count: if count == 0 { OPEN_COUNT } else { count },
                    register: global.register,
                    ids: [Some(global.id), global.counter]
                        .into_iter()
                        .flatten()
                        .collect(),
                    bound: Bound {
                        name: global.name.clone(),
                        class: match (letter, inner) {
                            (b's', Type::Sampler { .. }) => BindingClass::Sampler,
                            (b's' | b't', _) => BindingClass::Sampled,
                            (b'b', _) => BindingClass::Uniform,
                            _ => BindingClass::Storage,
                        },
                        space: 0,
                        register: 0,
                        count,
                        of: Some(inner.clone()),
                    },
                });
            }
            Home::Integer | Home::Truth => {}
        }
    }
    for block in 0..compiler.hlsl.blocks.len() {
        let own = &compiler.hlsl.blocks[block];
        let layout = layout(false);
        let mut members = own.members.clone();
        order_members(&mut members, layout);
        let of = write_block(compiler, block, members);
        let own = &compiler.hlsl.blocks[block];
        let is_used = used_members.iter().any(|&(used, _)| used == block);
        let (true, Type::Struct(inner)) = (is_used, &of) else {
            continue;
        };
        let variables: Vec<Variable> = inner
            .members
            .iter()
            .zip(layout.offsets(inner))
            .enumerate()
            .map(|(index, (member, offset))| {
                let layout = layout.marked(&member.marks);
                Variable {
                    name: member.name.clone(),
                    of: member.of.clone(),
                    layout,
                    offset,
                    bytes: layout.extent(&member.of).bytes,
                    is_used: used_members.contains(&(block, index)),
                    value: own.values.get(index).cloned().flatten(),
                }
            })
            .collect();
        let bytes = layout.extent(&of).bytes;
        settled.buffers.push(ConstantBuffer {
            name: own.name.clone(),
            is_texture: own.is_texture,
            bytes: bytes.next_multiple_of(REGISTER_BYTES),
            variables,
        });
        let (letter, class) = match own.is_texture {
            true => (b't', BindingClass::Sampled),
            false => (b'b', BindingClass::Uniform),
        };
        waiting.push(Waiting {
            order: own.order,
            letter,
            count: 1,
            register: own.register.filter(|register| register.letter == letter),
            ids: alloc::vec![own.id],
            bound: Bound {
                name: own.name.clone(),
                class,
                space: 0,
                register: 0,
                count: 1,
                of: None,
            },
        });
    }
    waiting.sort_by_key(|one| (one.register.is_none(), one.order));
    let mut taken: BTreeMap<(u8, u32), Taken> = BTreeMap::new();
    for one in waiting {
        let is_combined = matches!(one.bound.of, Some(Type::Image(image)) if image.has_sampler);
        let (space, number) = match one.register {
            Some(register) => {
                let own = taken.entry((one.letter, register.space)).or_default();
                own.take(register.number, one.count);
                (register.space, register.number)
            }
            None => (0, taken.entry((one.letter, 0)).or_default().give(one.count)),
        };
        if is_combined {
            let textures = taken.entry((b't', space)).or_default();
            textures.take(number, one.count);
        }
        for id in one.ids {
            bind(compiler, id, space, number);
        }
        settled.bindings.push(Bound {
            space,
            register: number,
            ..one.bound
        });
    }
}

fn settle_old(
    compiler: &mut Compiler<'_>,
    used: &BTreeSet<usize>,
    settled: &mut Settled,
) -> Result<()> {
    let layout = layout(true);
    let mut taken = Taken::default();
    let mut waiting = Vec::new();
    for &index in used {
        let global = &compiler.hlsl.globals[index];
        match (global.home, global.register) {
            (Home::Member { block, member }, register) => {
                let own = &compiler.hlsl.blocks[block].members[member];
                let bytes = layout.marked(&own.marks).extent(&own.of).bytes;
                waiting.push((register, block, member, bytes.div_ceil(REGISTER_BYTES)));
            }
            (Home::Integer | Home::Truth, Some(register)) => {
                settled.constants.push(StateConstant {
                    name: global.name.clone(),
                    set: match global.home {
                        Home::Truth => RegisterSet::Truth,
                        _ => RegisterSet::Integer,
                    },
                    register: register.number,
                    count: 1,
                    of: global.of.clone(),
                    value: None,
                });
            }
            _ => {}
        }
    }
    waiting.sort_by_key(|(register, ..)| register.is_none());
    for (register, block, member, count) in waiting {
        let number = match register {
            Some(register) => {
                taken.take(register.number, count);
                register.number
            }
            None => taken.give(count),
        };
        if number.saturating_add(count) > MOST_FLOAT_REGISTERS {
            return fault(Place::default(), "the constants don't fit the registers");
        }
        let own = &mut compiler.hlsl.blocks[block];
        own.members[member].marks.offset = Some(REGISTER_BYTES * number);
        settled.constants.push(StateConstant {
            name: match block {
                PARAMETERS => Rc::from(alloc::format!("${}", own.members[member].name)),
                _ => own.members[member].name.clone(),
            },
            set: RegisterSet::Float,
            register: number,
            count,
            of: own.members[member].of.clone(),
            value: own.values[member].clone(),
        });
    }
    for block in [GLOBALS, PARAMETERS] {
        let mut members = compiler.hlsl.blocks[block].members.clone();
        for member in &mut members {
            member.marks.offset.get_or_insert(0);
        }
        write_block(compiler, block, members);
        let id = compiler.hlsl.blocks[block].id;
        bind(compiler, id, 0, FLOAT_CONSTANTS);
    }
    settle_samplers(compiler, used, settled);
    settled.constants.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(())
}

fn settle_samplers(compiler: &mut Compiler<'_>, used: &BTreeSet<usize>, settled: &mut Settled) {
    struct Sampler {
        global: usize,
        id: Id,
        name: Name,
        of: Type,
        register: Option<Register>,
        dimension: ImageDimension,
    }
    let mut samplers = Vec::new();
    for &index in used {
        let global = &compiler.hlsl.globals[index];
        let Home::Resource { letter: b's' } = global.home else {
            continue;
        };
        let known = match global.of.innermost() {
            Type::Image(image) => Some(image.dimension),
            _ => global.dimension,
        };
        let is_paired = compiler
            .hlsl
            .pairs
            .iter()
            .any(|pair| pair.sampler == global.id);
        if known.is_none() && is_paired {
            continue;
        }
        let dimension = known.unwrap_or(ImageDimension::Two);
        samplers.push(Sampler {
            global: index,
            id: global.id,
            name: global.name.clone(),
            of: global.of.around(Type::Image(sampled(dimension))),
            register: global.register,
            dimension,
        });
    }
    for pair in &compiler.hlsl.pairs {
        let find = |id: Id| {
            let index = compiler.hlsl.owners[&id];
            (index, &compiler.hlsl.globals[index])
        };
        let ((_, texture), (index, sampler)) = (find(pair.texture), find(pair.sampler));
        samplers.push(Sampler {
            global: index,
            id: pair.id,
            name: Rc::from(alloc::format!("{}+{}", sampler.name, texture.name)),
            of: Type::Image(pair.of),
            register: sampler.register,
            dimension: pair.of.dimension,
        });
    }
    samplers.sort_by_key(|sampler| (sampler.register.is_none(), sampler.global));
    let mut taken = Taken::default();
    for sampler in samplers {
        let count = count_of(&sampler.of).max(1);
        let is_free = |register: &Register| {
            taken
                .0
                .iter()
                .all(|&(start, end)| register.number >= end || register.number + count <= start)
        };
        let number = match sampler.register.filter(is_free) {
            Some(register) => {
                taken.take(register.number, count);
                register.number
            }
            None => taken.give(count),
        };
        compiler.module.retype(sampler.id, sampler.of.clone());
        bind(compiler, sampler.id, 0, number);
        let state = &compiler.hlsl.old_state.samplers;
        let is_shadow = state.get(number as usize).is_some_and(|state| {
            state.is_shadow && state.dimension == dimension_of(sampler.dimension)
        });
        if is_shadow && !compiler.hlsl.shadows.contains(&sampler.global) {
            settled.shadows.push(sampler.global);
        }
        settled.constants.push(StateConstant {
            name: sampler.name,
            set: RegisterSet::Sampler,
            register: number,
            count,
            of: sampler.of.innermost().clone(),
            value: None,
        });
    }
    settled.shadows.dedup();
}

fn dimension_of(dimension: ImageDimension) -> Dimension {
    match dimension {
        ImageDimension::Cube => Dimension::Cube,
        ImageDimension::Three => Dimension::Three,
        _ => Dimension::Two,
    }
}
