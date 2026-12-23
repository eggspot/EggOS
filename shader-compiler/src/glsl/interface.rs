//! What a GLSL program declares outside its functions: uniforms, blocks, counters, what goes
//! from stage to stage, and how a stage runs.

use super::{Found, FoundKind, types};
use crate::ir::Stage;
use crate::source::assemble::Id;
use crate::source::compile::{Compiler, Symbol};
use crate::source::tree::{BlockSyntax, Declaration, FunctionSyntax, Item, Name, Qualifiers};
use crate::source::types::{ImageType, Layout, Marks, Member, Rule, Scalar, Type};
use crate::source::value::{Held, Operand, Pointer};
use crate::source::{Place, Result, fault};
use crate::spirv::numbers::{class, decoration};
use alloc::rc::Rc;
use alloc::vec::Vec;

/// The set of uniform blocks, storage blocks and textures, each kind numbered on its own.
pub const COMMON_SET: u32 = 0;
/// The set of storage images.
pub const IMAGE_SET: u32 = 1;
/// The set of atomic counter buffers, each at the number the program gives it.
pub const COUNTER_SET: u32 = 2;
/// The binding of the block all uniforms outside blocks are in.
pub const DEFAULT_BLOCK: u32 = 0;

pub(super) const DEFAULT_LAYOUT: Layout = Layout {
    rule: Rule::Std140,
    is_interleaved: false,
};
pub(super) const COUNTER_LAYOUT: Layout = Layout {
    rule: Rule::Std430,
    is_interleaved: false,
};

/// What a name declared twice, by two sources of a stage, was declared as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Known {
    Uniform,
    Counter,
    UniformBlock,
    StorageBlock,
    Input,
    Output,
    Shared,
    Plain,
}

/// Which way a value passes between stages, and whether it is a whole patch's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Side {
    pub is_output: bool,
    pub is_patch: bool,
}

impl Side {
    /// Whether each vertex of a primitive or a patch has its own, in an array around it.
    pub fn is_per_vertex(self, stage: Stage) -> bool {
        !self.is_patch
            && match stage {
                Stage::TessellationControl => true,
                Stage::TessellationEvaluation | Stage::Geometry => !self.is_output,
                _ => false,
            }
    }
}

/// Words of a stage's `in` layout, their execution modes, and a primitive's vertices.
const INPUT_MODES: [(&str, u32, u32); 18] = [
    ("points", 19, 1),
    ("lines", 20, 2),
    ("lines_adjacency", 21, 4),
    ("triangles", 22, 3),
    ("triangles_adjacency", 23, 6),
    ("quads", 24, 0),
    ("isolines", 25, 0),
    ("equal_spacing", 1, 0),
    ("fractional_even_spacing", 2, 0),
    ("fractional_odd_spacing", 3, 0),
    ("cw", 4, 0),
    ("ccw", 5, 0),
    ("point_mode", 10, 0),
    ("early_fragment_tests", 9, 0),
    ("pixel_interlock_ordered", 5366, 0),
    ("pixel_interlock_unordered", 5367, 0),
    ("sample_interlock_ordered", 5368, 0),
    ("sample_interlock_unordered", 5369, 0),
];
const OUTPUT_MODES: [(&str, u32); 3] = [("points", 27), ("line_strip", 28), ("triangle_strip", 29)];
const DEPTH_MODES: [(&str, u32); 3] = [
    ("depth_greater", 14),
    ("depth_less", 15),
    ("depth_unchanged", 16),
];
const VERTICES: u32 = 26;

/// What a function that names a stage's `in` or `out` layout says for all of it.
pub(super) fn set_modes(compiler: &mut Compiler<'_>, marks: &Marks) {
    let is_input = marks.has("in");
    let modes = &mut compiler.glsl.modes;
    for (word, number) in &marks.layout {
        let given = number.unwrap_or(0);
        match (&**word, is_input) {
            ("invocations", true) => {
                modes.words.insert(0, alloc::vec![given]);
            }
            ("local_size_x", true) => modes.workgroup[0] = given,
            ("local_size_y", true) => modes.workgroup[1] = given,
            ("local_size_z", true) => modes.workgroup[2] = given,
            ("vertices" | "max_vertices", false) => {
                modes.vertices = given;
                modes.words.insert(VERTICES, alloc::vec![given]);
            }
            (word, true) => {
                if let Some(&(_, mode, count)) =
                    INPUT_MODES.iter().find(|(known, ..)| *known == word)
                {
                    modes.words.insert(mode, Vec::new());
                    if count != 0 {
                        modes.input_vertices = count;
                    }
                }
            }
            (word, false) => {
                if let Some(&(_, mode)) = OUTPUT_MODES.iter().find(|(known, _)| *known == word) {
                    modes.words.insert(mode, Vec::new());
                }
            }
        }
    }
}

/// Declares an item of a source.
pub(crate) fn item(compiler: &mut Compiler<'_>, item: &Item) -> Result<()> {
    match item {
        Item::Function(syntax) => function(compiler, syntax),
        Item::Declare(declaration) => declare(compiler, declaration),
        Item::Block(syntax) => block(compiler, syntax),
        Item::Qualify(place, qualifiers, names) => qualify(compiler, *place, qualifiers, names),
        Item::Alias(..) | Item::MatrixOrder { .. } => Ok(()),
    }
}

fn function(compiler: &mut Compiler<'_>, syntax: &Rc<FunctionSyntax>) -> Result<()> {
    let is_type = syntax.qualifiers.has("subroutine")
        && syntax.qualifiers.subroutines.is_empty()
        && syntax.body.is_none();
    if is_type {
        let of = Type::Subroutine(syntax.name.clone());
        compiler.define(&syntax.name, Symbol::Type(of));
        return Ok(());
    }
    compiler.declare_function(syntax)
}

fn qualify(
    compiler: &mut Compiler<'_>,
    place: Place,
    qualifiers: &Qualifiers,
    names: &[Name],
) -> Result<()> {
    let marks = compiler.marks(qualifiers, None)?;
    if names.iter().any(|name| &**name == "atomic_uint") {
        let binding = marks.number("binding").unwrap_or(0);
        let offset = marks.number("offset").unwrap_or(0);
        compiler.glsl.counter_ends.insert(binding, offset);
        return Ok(());
    }
    if !names.is_empty() {
        return Ok(());
    }
    if marks.has("uniform") {
        change_layout(&mut compiler.glsl.uniform_layout, &marks);
    } else if marks.has("buffer") {
        change_layout(&mut compiler.glsl.storage_layout, &marks);
    } else if marks.has("in") || marks.has("out") {
        set_modes(compiler, &marks);
        if marks.has("out") {
            let given = &mut compiler.glsl.capture;
            given.buffer = marks.number("xfb_buffer").unwrap_or(given.buffer);
            given.stream = marks.number("stream").unwrap_or(given.stream);
            if let Some(stride) = marks.number("xfb_stride") {
                set_stride(compiler, &marks, stride, place)?;
            }
        }
    }
    Ok(())
}

fn set_stride(compiler: &mut Compiler<'_>, marks: &Marks, stride: u32, place: Place) -> Result<()> {
    let capture = &mut compiler.glsl.capture;
    let buffer = marks.number("xfb_buffer").unwrap_or(capture.buffer);
    match capture.strides.get_mut(buffer as usize) {
        Some(own) => {
            *own = stride;
            Ok(())
        }
        None => fault(place, "there are four capture buffers"),
    }
}

fn change_layout(layout: &mut Layout, marks: &Marks) {
    for (word, rule) in [
        ("std140", Rule::Std140),
        ("shared", Rule::Std140),
        ("packed", Rule::Std140),
        ("std430", Rule::Std430),
    ] {
        if marks.says(word) {
            layout.rule = rule;
        }
    }
    *layout = layout.marked(marks);
}

/// `marks` with where captured vertices go, when it isn't said.
fn with_capture(compiler: &Compiler<'_>, mut marks: Marks) -> Marks {
    for (word, number) in [
        ("xfb_buffer", compiler.glsl.capture.buffer),
        ("stream", compiler.glsl.capture.stream),
    ] {
        if marks.number(word).is_none() {
            marks.layout.push((Rc::from(word), Some(number)));
        }
    }
    marks
}

fn declare(compiler: &mut Compiler<'_>, declaration: &Declaration) -> Result<()> {
    let qualifiers = &declaration.qualifiers;
    let is_fragment = compiler.stage == Stage::Fragment;
    let is_varying = qualifiers.has("varying");
    let is_input = qualifiers.has("in") || qualifiers.has("attribute") || is_varying && is_fragment;
    let is_output = qualifiers.has("out") || is_varying && !is_fragment;
    let is_uniform = qualifiers.has("uniform");
    let is_shared = qualifiers.has("shared");
    let is_own = |name: &Name| !name.starts_with("gl_");
    let is_plain = !(is_input || is_output || is_uniform || is_shared);
    if is_plain && declaration.names.iter().all(|name| is_own(&name.name)) {
        return plain(compiler, declaration);
    }
    let base = compiler.resolve(&declaration.of)?;
    for declarator in &declaration.names {
        let (name, place) = (&declarator.name, declarator.place);
        let mut of = compiler.arrayed(base.clone(), &declarator.dimensions)?;
        let marks = compiler.marks(qualifiers, Some(declarator))?;
        if !is_own(name) && !is_uniform && !qualifiers.has("attribute") {
            redeclare(compiler, name, of, marks, place)?;
            continue;
        }
        let side = Side {
            is_output,
            is_patch: qualifiers.has("patch"),
        };
        let operand = if is_uniform {
            let value = match declarator.value {
                Some(_) => compiler.initial(declarator, &mut of)?,
                None => None,
            };
            let value = match value.as_ref().map(Operand::known) {
                Some(None) => return fault(place, "a uniform starts with a constant"),
                Some(Some(known)) => Some(known.clone()),
                None => None,
            };
            let key = match of.innermost() {
                Type::Subroutine(_) => {
                    let stage = compiler.stage as u32;
                    Rc::from(alloc::format!("subroutine#{stage}#{name}"))
                }
                _ => name.clone(),
            };
            let root = Found {
                root: name.clone(),
                location: marks.number("location"),
                value,
                ..Found::new(FoundKind::Uniform, key, of, marks)
            };
            uniform(compiler, root, place)?
        } else if is_shared {
            shared(compiler, name, of)
        } else if is_input && compiler.stage == Stage::Vertex {
            attribute(compiler, name, of, &marks)
        } else if is_output && is_fragment {
            colour(compiler, name, of, &marks)
        } else {
            let marks = with_capture(compiler, marks);
            varying(compiler, name, of, side, &marks)
        };
        compiler.define_global(name, operand);
    }
    Ok(())
}

/// Variables of the program itself; a name another source of the stage has too is the same.
fn plain(compiler: &mut Compiler<'_>, declaration: &Declaration) -> Result<()> {
    let is_constant = declaration.qualifiers.has("const");
    let is_known = |compiler: &Compiler<'_>, name: &Name| {
        let key = (Known::Plain, name.clone());
        compiler.glsl.known.get(&key).cloned()
    };
    let is_new = is_constant
        || declaration
            .names
            .iter()
            .all(|name| is_known(compiler, &name.name).is_none());
    if is_new {
        compiler.declare_variables(declaration, true)?;
        for declarator in &declaration.names {
            if let (false, Some(Symbol::Operand(operand))) =
                (is_constant, compiler.symbol(&declarator.name))
            {
                let operand = operand.clone();
                let key = (Known::Plain, declarator.name.clone());
                compiler.glsl.known.insert(key, operand);
            }
        }
        return Ok(());
    }
    for declarator in &declaration.names {
        let own = Declaration {
            names: alloc::vec![declarator.clone()],
            ..declaration.clone()
        };
        let Some(before) = is_known(compiler, &declarator.name) else {
            plain(compiler, &own)?;
            continue;
        };
        let base = compiler.resolve(&declaration.of)?;
        let mut of = compiler.arrayed(base, &declarator.dimensions)?;
        if let Some(value) = compiler.initial(declarator, &mut of)? {
            let value = compiler.convert(&value, &before.of, declarator.place)?;
            compiler.store(&before, &value, declarator.place)?;
        }
        compiler.define_global(&declarator.name, before);
    }
    Ok(())
}

/// Keeps what the program says about one of the language's own names.
fn redeclare(
    compiler: &mut Compiler<'_>,
    name: &Name,
    of: Type,
    marks: Marks,
    place: Place,
) -> Result<()> {
    if let Some(stride) = marks.number("xfb_stride") {
        set_stride(compiler, &marks, stride, place)?;
    }
    if &**name == "gl_FragDepth" {
        for (word, mode) in DEPTH_MODES {
            if marks.says(word) {
                compiler.glsl.modes.words.insert(mode, Vec::new());
            }
        }
    }
    let marks = with_capture(compiler, marks);
    compiler.glsl.redeclared.insert(name.clone(), (of, marks));
    Ok(())
}

fn shared(compiler: &mut Compiler<'_>, name: &Name, of: Type) -> Operand {
    let key = (Known::Shared, name.clone());
    if let Some(operand) = compiler.glsl.known.get(&key) {
        return operand.clone();
    }
    let id = compiler
        .module
        .variable(class::WORKGROUP, of.clone(), None, None);
    let operand = Operand::place(of, id);
    compiler.glsl.known.insert(key, operand.clone());
    operand
}

/// A uniform outside blocks, a struct with textures in it a part at a time.
fn uniform(compiler: &mut Compiler<'_>, given: Found, place: Place) -> Result<Operand> {
    if given.of.has_objects() {
        return match given.of.innermost().clone() {
            Type::Struct(inner) => {
                let mut dimensions = alloc::string::String::new();
                let mut path = given.path.clone();
                let mut around = &given.of;
                while let Type::Array(element, _) = around {
                    dimensions.push_str("[]");
                    path.push(None);
                    around = element;
                }
                let mut parts = Vec::with_capacity(inner.members.len());
                for (index, member) in (0..).zip(&inner.members) {
                    let mut path = path.clone();
                    path.push(Some(index));
                    let part = Found {
                        key: Rc::from(alloc::format!("{}{dimensions}.{}", given.key, member.name)),
                        of: given.of.around(member.of.clone()),
                        path,
                        value: None,
                        ..given.clone()
                    };
                    parts.push(uniform(compiler, part, place)?);
                }
                Ok(Operand {
                    of: given.of,
                    held: Held::Parts(parts),
                })
            }
            Type::Counter => counter(compiler, given, place),
            Type::Image(image) => Ok(opaque(compiler, given, image)),
            _ => fault(place, "a uniform can't be this"),
        };
    }
    let key = (Known::Uniform, given.key.clone());
    if let Some(operand) = compiler.glsl.known.get(&key) {
        return Ok(operand.clone());
    }
    let mut of = given.of.clone();
    let operand = match compiler.glsl.plan {
        None => {
            let id = compiler
                .module
                .variable(class::PRIVATE, of.clone(), None, None);
            compiler.glsl.record(given, id);
            Operand::fixed(of, id)
        }
        Some(plan) => match plan.members.get(&given.key) {
            None => {
                let zero = compiler.private(closed(of));
                Operand::fixed(zero.of.clone(), zero.id())
            }
            Some((index, planned)) => {
                if matches!(of, Type::Array(_, None)) {
                    of = planned.clone();
                }
                let block = compiler.default_block(plan.default_block.as_ref());
                let id = compiler.before_all(|compiler| {
                    let step = compiler.module.number(*index);
                    Ok(compiler.chain(block, &[step]))
                })?;
                Operand {
                    of,
                    held: Held::Place(Pointer {
                        layout: Some(DEFAULT_LAYOUT),
                        is_fixed: true,
                        ..Pointer::new(id)
                    }),
                }
            }
        },
    };
    compiler.glsl.known.insert(key, operand.clone());
    Ok(operand)
}

/// `of` with one element where its length was never said.
fn closed(of: Type) -> Type {
    match of {
        Type::Array(element, None) => Type::Array(element, Some(1)),
        of => of,
    }
}

/// A texture with its sampler, or a storage image.
fn opaque(compiler: &mut Compiler<'_>, given: Found, image: ImageType) -> Operand {
    let key = (Known::Uniform, given.key.clone());
    if let Some(operand) = compiler.glsl.known.get(&key) {
        return operand.clone();
    }
    let format = given
        .marks
        .layout
        .iter()
        .find_map(|(word, _)| types::format(word))
        .unwrap_or(0);
    let of = given.of.around(Type::Image(ImageType { format, ..image }));
    let id = compiler
        .module
        .variable(class::UNIFORM_CONSTANT, of.clone(), None, None);
    let binding = compiler
        .glsl
        .plan
        .and_then(|plan| plan.bindings.get(&given.key))
        .copied()
        .unwrap_or(0);
    let set = match image.is_storage {
        true => IMAGE_SET,
        false => COMMON_SET,
    };
    bind(compiler, id, set, binding);
    for (word, kind) in [
        ("coherent", decoration::COHERENT),
        ("volatile", decoration::VOLATILE),
    ] {
        if given.marks.has(word) {
            compiler.module.decorate(id, kind, &[]);
        }
    }
    let operand = Operand::fixed(of.clone(), id);
    compiler.glsl.record(Found { of, ..given }, id);
    compiler.glsl.known.insert(key, operand.clone());
    operand
}

fn bind(compiler: &mut Compiler<'_>, id: Id, set: u32, binding: u32) {
    let module = &mut compiler.module;
    module.decorate(id, decoration::DESCRIPTOR_SET, &[set]);
    module.decorate(id, decoration::BINDING, &[binding]);
}

/// An atomic counter, or an array of them.
fn counter(compiler: &mut Compiler<'_>, given: Found, place: Place) -> Result<Operand> {
    let key = (Known::Counter, given.key.clone());
    if let Some(operand) = compiler.glsl.known.get(&key) {
        return Ok(operand.clone());
    }
    let words = given.of.around(Type::scalar(Scalar::Uint));
    let Some(count) = words.count() else {
        return fault(place, "an array of counters needs its length");
    };
    let binding = given.marks.number("binding").unwrap_or(0);
    let end = compiler.glsl.counter_ends.entry(binding).or_default();
    let offset = given.marks.number("offset").unwrap_or(*end);
    if offset % 4 != 0 {
        return fault(place, "a counter lies at a multiple of four bytes");
    }
    *end = offset.saturating_add(4 * count);
    let of = given.of.clone();
    let id = match compiler.glsl.plan {
        None => {
            let id = compiler.module.variable(class::PRIVATE, words, None, None);
            let kind = FoundKind::Counter { binding, offset };
            compiler.glsl.record(Found { kind, ..given }, id);
            id
        }
        Some(plan) => {
            let planned = plan.counters.get(&binding);
            let found = planned.and_then(|(whole, members)| {
                let index = members.iter().position(|member| *member == given.key)?;
                Some((whole.clone(), crate::ir::number(index)))
            });
            match found {
                None => compiler.private(words).id(),
                Some((whole, index)) => {
                    let block = match compiler.glsl.counter_blocks.get(&binding) {
                        Some(&block) => block,
                        None => {
                            let block = compiler.module.variable(
                                class::STORAGE_BUFFER,
                                whole,
                                Some(COUNTER_LAYOUT),
                                None,
                            );
                            bind(compiler, block, COUNTER_SET, binding);
                            compiler.glsl.counter_blocks.insert(binding, block);
                            block
                        }
                    };
                    compiler.before_all(|compiler| {
                        let step = compiler.module.number(index);
                        Ok(compiler.chain(block, &[step]))
                    })?
                }
            }
        }
    };
    let operand = Operand::fixed(of, id);
    compiler.glsl.known.insert(key, operand.clone());
    Ok(operand)
}

fn attribute(compiler: &mut Compiler<'_>, name: &Name, of: Type, marks: &Marks) -> Operand {
    let key = (Known::Input, name.clone());
    if let Some(operand) = compiler.glsl.known.get(&key) {
        return operand.clone();
    }
    let slot = compiler
        .glsl
        .plan
        .map(|plan| plan.attributes.get(name).copied());
    let operand = match slot {
        Some(None) => {
            let zero = compiler.private(closed(of));
            Operand::fixed(zero.of.clone(), zero.id())
        }
        slot => {
            let id = compiler
                .module
                .variable(class::INPUT, of.clone(), None, None);
            if let Some(Some(slot)) = slot {
                compiler.module.decorate(id, decoration::LOCATION, &[slot]);
            }
            compiler.interface.push(id);
            let found = Found::new(
                FoundKind::Attribute,
                name.clone(),
                of.clone(),
                marks.clone(),
            );
            compiler.glsl.record(found, id);
            Operand::fixed(of, id)
        }
    };
    compiler.glsl.known.insert(key, operand.clone());
    operand
}

/// A colour a fragment shader gives under a name of its own.
fn colour(compiler: &mut Compiler<'_>, name: &Name, of: Type, marks: &Marks) -> Operand {
    let key = (Known::Output, name.clone());
    if let Some(operand) = compiler.glsl.known.get(&key) {
        return operand.clone();
    }
    let place = compiler
        .glsl
        .plan
        .map(|plan| plan.colours.get(name).copied());
    let operand = match place {
        Some(None) => compiler.private(closed(of)),
        place => {
            let (location, index) = place.flatten().unwrap_or((0, 0));
            let operand = compiler.colour_output(of.clone(), location, index);
            let is_first = location == 0 && index == 0 && place.is_some();
            if is_first {
                compiler.glsl.first_colour = Some(operand.clone());
            }
            let found = Found::new(FoundKind::Colour, name.clone(), of, marks.clone());
            compiler.glsl.record(found, operand.id());
            operand
        }
    };
    compiler.glsl.known.insert(key, operand.clone());
    operand
}

/// `of` with the vertices of a primitive or a patch where the array around it has no length.
fn settled(compiler: &Compiler<'_>, of: Type, side: Side) -> Type {
    let modes = &compiler.glsl.modes;
    match of {
        Type::Array(element, None) if side.is_per_vertex(compiler.stage) => {
            let count = match (compiler.stage, side.is_output) {
                (Stage::Geometry, _) => modes.input_vertices,
                (_, true) => modes.vertices,
                _ => super::builtin::MOST_PATCH_VERTICES,
            };
            Type::Array(element, Some(count.max(1)))
        }
        of => of,
    }
}

/// A value one stage hands to the next, known to both as `name`.
pub(crate) fn varying(
    compiler: &mut Compiler<'_>,
    name: &Name,
    of: Type,
    side: Side,
    marks: &Marks,
) -> Operand {
    let known = match side.is_output {
        true => Known::Output,
        false => Known::Input,
    };
    let key = (known, name.clone());
    if let Some(operand) = compiler.glsl.known.get(&key) {
        return operand.clone();
    }
    let mut of = settled(compiler, of, side);
    let planned = compiler.glsl.plan.map(|plan| {
        if let (Type::Array(element, None), Some(&length)) = (&of, plan.lengths.get(name)) {
            of = Type::Array(element.clone(), Some(length));
        }
        plan.slots
            .get(&(compiler.stage, side.is_output, name.clone()))
            .copied()
    });
    let operand = match planned {
        Some(None) => {
            let zero = compiler.private(closed(of));
            match side.is_output {
                true => zero,
                false => Operand::fixed(zero.of.clone(), zero.id()),
            }
        }
        planned => {
            let class = match side.is_output {
                true => class::OUTPUT,
                false => class::INPUT,
            };
            let id = compiler.module.variable(class, of.clone(), None, None);
            if let Some(Some((location, component))) = planned {
                compiler
                    .module
                    .decorate(id, decoration::LOCATION, &[location]);
                compiler
                    .module
                    .decorate(id, decoration::COMPONENT, &[component]);
            }
            decorate(compiler, name, id, &of, side, marks);
            compiler.interface.push(id);
            let found = Found::new(
                FoundKind::Varying(side),
                name.clone(),
                of.clone(),
                marks.clone(),
            );
            compiler.glsl.record(found, id);
            match side.is_output {
                true => Operand::place(of, id),
                false => Operand::fixed(of, id),
            }
        }
    };
    compiler.glsl.known.insert(key, operand.clone());
    operand
}

/// Whether a fragment takes the value of one vertex and none between them.
pub(super) fn is_flat(of: &Type, marks: &Marks) -> bool {
    marks.has("flat") || of.has(&|scalar| scalar.is_integer() || scalar == Scalar::Double)
}

fn decorate(
    compiler: &mut Compiler<'_>,
    name: &Name,
    id: Id,
    of: &Type,
    side: Side,
    marks: &Marks,
) {
    let is_colour = name.starts_with("gl_") && name.ends_with("Color");
    let is_flat_colour = is_colour
        && (compiler.glsl.settings.is_flat
            || ["gl_Color", "gl_SecondaryColor"].iter().any(|own| {
                let redeclared = compiler.glsl.redeclared.get(*own);
                redeclared.is_some_and(|(_, marks)| marks.has("flat"))
            }));
    let is_input = compiler.stage == Stage::Fragment;
    let kinds = [
        (
            is_input && (is_flat(of, marks) || is_flat_colour),
            decoration::FLAT,
        ),
        (marks.has("noperspective"), decoration::NO_PERSPECTIVE),
        (marks.has("centroid"), decoration::CENTROID),
        (marks.has("sample"), decoration::SAMPLE),
        (side.is_patch, decoration::PATCH),
    ];
    for (_, kind) in kinds.iter().filter(|(is_so, _)| *is_so) {
        compiler.module.decorate(id, *kind, &[]);
    }
    let stream = marks.number("stream").unwrap_or(0);
    if side.is_output && compiler.stage == Stage::Geometry && stream != 0 {
        compiler.module.decorate(id, decoration::STREAM, &[stream]);
    }
}

fn block(compiler: &mut Compiler<'_>, syntax: &BlockSyntax) -> Result<()> {
    let marks = compiler.marks(&syntax.qualifiers, None)?;
    let members = compiler.members(&syntax.members)?;
    let is_storage = marks.has("buffer");
    if is_storage || marks.has("uniform") {
        return memory_block(compiler, syntax, &marks, members, is_storage);
    }
    let side = Side {
        is_output: marks.has("out"),
        is_patch: marks.has("patch"),
    };
    let members = passed_members(compiler, &marks, members, side, syntax.place)?;
    if &*syntax.name == "gl_PerVertex" {
        for member in members {
            redeclare(
                compiler,
                &member.name,
                member.of,
                member.marks,
                syntax.place,
            )?;
        }
        return Ok(());
    }
    let whole = compiler.new_struct(syntax.name.clone(), members.clone(), Vec::new());
    let whole = match &syntax.instance {
        Some(instance) => compiler.arrayed(whole, &instance.dimensions)?,
        None => whole,
    };
    let whole = settled(compiler, whole, side);
    let mut parts = Vec::with_capacity(members.len());
    for member in &members {
        let key: Name = Rc::from(alloc::format!("{}.{}", syntax.name, member.name));
        let of = whole.around(member.of.clone());
        let part = varying(compiler, &key, of, side, &member.marks);
        if syntax.instance.is_none() {
            compiler.define_global(&member.name, part.clone());
        }
        parts.push(part);
    }
    if let Some(instance) = &syntax.instance {
        let operand = Operand {
            of: whole,
            held: Held::Parts(parts),
        };
        compiler.define_global(&instance.name, operand);
    }
    Ok(())
}

/// The members of a block between stages, each with what the block says for all of them.
fn passed_members(
    compiler: &mut Compiler<'_>,
    block: &Marks,
    mut members: Vec<Member>,
    side: Side,
    place: Place,
) -> Result<Vec<Member>> {
    if let Some(stride) = block.number("xfb_stride") {
        set_stride(compiler, block, stride, place)?;
    }
    let mut location = block.number("location");
    let mut offset = block.number("xfb_offset");
    for member in &mut members {
        member.marks.words.extend(block.words.iter().cloned());
        for word in ["xfb_buffer", "stream"] {
            if let (None, Some(number)) = (member.marks.number(word), block.number(word)) {
                member.marks.layout.push((Rc::from(word), Some(number)));
            }
        }
        location = member.marks.number("location").or(location);
        if let Some(own) = &mut location {
            let slots = super::slots(&member.of);
            member.marks.layout.push((Rc::from("location"), Some(*own)));
            *own = own.saturating_add(slots);
        }
        let own_offset = member.marks.number("xfb_offset");
        if let (Some(start), true) = (own_offset.or(offset), side.is_output) {
            let is_wide = member.of.has(&|scalar| scalar == Scalar::Double);
            let start = match (own_offset, is_wide) {
                (None, true) => start.next_multiple_of(8),
                _ => start,
            };
            member
                .marks
                .layout
                .push((Rc::from("xfb_offset"), Some(start)));
            if offset.is_some() {
                offset = Some(start.saturating_add(4 * super::components(&member.of)));
            }
        }
        member.marks = with_capture(compiler, core::mem::take(&mut member.marks));
    }
    Ok(members)
}

/// A uniform or a storage block.
fn memory_block(
    compiler: &mut Compiler<'_>,
    syntax: &BlockSyntax,
    marks: &Marks,
    mut members: Vec<Member>,
    is_storage: bool,
) -> Result<()> {
    let known = match is_storage {
        true => Known::StorageBlock,
        false => Known::UniformBlock,
    };
    let key = (known, syntax.name.clone());
    let whole = match compiler.glsl.known.get(&key) {
        Some(operand) => operand.clone(),
        None => {
            let mut layout = match is_storage {
                true => compiler.glsl.storage_layout,
                false => compiler.glsl.uniform_layout,
            };
            change_layout(&mut layout, marks);
            for member in &mut members {
                let words = ["coherent", "volatile", "readonly"];
                let own = marks.words.iter().filter(|word| words.contains(&&***word));
                member.marks.words.extend(own.cloned());
            }
            let of = compiler.new_struct(syntax.name.clone(), members.clone(), Vec::new());
            let of = match &syntax.instance {
                Some(instance) => compiler.arrayed(of, &instance.dimensions)?,
                None => of,
            };
            let class = match is_storage {
                true => class::STORAGE_BUFFER,
                false => class::UNIFORM,
            };
            let id = compiler
                .module
                .variable(class, of.clone(), Some(layout), None);
            let place = (is_storage, syntax.name.clone());
            let binding = compiler
                .glsl
                .plan
                .and_then(|plan| plan.blocks.get(&place))
                .copied()
                .unwrap_or(0);
            bind(compiler, id, COMMON_SET, binding);
            let kind = FoundKind::Block {
                is_storage,
                layout,
                has_instance: syntax.instance.is_some(),
            };
            let found = Found::new(kind, syntax.name.clone(), of.clone(), marks.clone());
            compiler.glsl.record(found, id);
            let operand = Operand {
                of,
                held: Held::Place(Pointer {
                    layout: Some(layout),
                    is_fixed: !is_storage || marks.has("readonly"),
                    ..Pointer::new(id)
                }),
            };
            compiler.glsl.known.insert(key, operand.clone());
            operand
        }
    };
    if let Some(instance) = &syntax.instance {
        compiler.define_global(&instance.name, whole);
        return Ok(());
    }
    for member in &members {
        let part =
            compiler.before_all(|compiler| compiler.member(&whole, &member.name, syntax.place))?;
        compiler.glsl.belongs(part.id(), whole.id());
        compiler.define_global(&member.name, part);
    }
    Ok(())
}
