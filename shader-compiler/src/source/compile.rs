//! A source being compiled: its scopes, types, variables and functions.

use super::assemble::{Assembler, Id, put};
use super::tree::{
    Declaration, Declarator, Dimensions, FunctionSyntax, Name, Parameter, Qualifiers, StructSyntax,
    TypeName, TypeSyntax,
};
use super::types::{Marks, Member, Scalar, Struct, Type};
use super::value::{Held, Operand, Pointer, code, distance};
use super::{Dialect, Fault, Place, Result, fault};
use crate::ir::{BindingClass, Stage};
use crate::spirv::numbers::{class, decoration};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;

const MOST_FAULTS: usize = 64;
const MOST_INLINE: u32 = 32;
const MOST_LENGTH: u32 = 1 << 20;

/// What a name means.
#[derive(Debug, Clone)]
pub(crate) enum Symbol {
    Type(Type),
    Operand(Operand),
}

type Scope = BTreeMap<Name, Symbol>;

/// How a parameter's value goes in and out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    In,
    Out,
    InOut,
    /// The place itself: resources, and what is too large to copy.
    Reference,
}

#[derive(Debug, Clone)]
pub(crate) struct Formal {
    pub name: Name,
    pub of: Type,
    pub direction: Direction,
    pub default: Option<super::tree::Expression>,
}

#[derive(Debug)]
pub(crate) struct Function {
    pub name: Name,
    pub id: Id,
    pub result: Type,
    pub parameters: Vec<Formal>,
    /// The struct it is a method of.
    pub this: Option<Type>,
    /// The code itself is written where it is called, because resources go in or out of it.
    pub is_inline: bool,
    pub syntax: Rc<FunctionSyntax>,
}

/// What a function written where it is called gives back.
#[derive(Debug, Default)]
pub(crate) struct Inlined {
    /// The result, when a part of it is a resource.
    pub value: Option<Operand>,
    /// How many statements are around the one being written.
    pub depth: u32,
    /// Where any other result goes, and what comes after the function's code.
    pub target: Option<(Operand, Id)>,
}

/// The instructions of a function being written.
#[derive(Debug, Default)]
pub(crate) struct Code {
    /// The function they are of; 0 for what runs before the program.
    pub function: Id,
    pub words: Vec<u32>,
    pub variables: Vec<u32>,
    /// The block has its last instruction.
    pub is_ended: bool,
    /// Where `break` and `continue` go.
    pub breaks: Vec<Id>,
    pub continues: Vec<Id>,
    pub result: Option<Type>,
    pub inlined: Option<Inlined>,
}

/// A source being compiled.
#[derive(Debug)]
pub(crate) struct Compiler<'a> {
    pub dialect: Dialect,
    pub stage: Stage,
    pub module: Assembler,
    /// The outermost is the whole program's.
    pub scopes: Vec<Scope>,
    pub functions: BTreeMap<Name, Vec<Rc<Function>>>,
    /// The function being written; outside of any, what runs before the program.
    pub code: Code,
    pub faults: Vec<Fault>,
    /// The buffers and images whose binding isn't the kind their type says.
    pub classes: BTreeMap<Id, BindingClass>,
    /// The inputs and outputs in use.
    pub interface: Vec<Id>,
    /// The variables of the pipeline's own values, by number and whether they are written.
    pub built_ins: BTreeMap<(u32, bool), Operand>,
    /// For each variable of unknown length, one more than the highest element used.
    pub lengths: BTreeMap<Id, u32>,
    /// Sums and products are computed exactly as they are written.
    pub is_exact: bool,
    pub structs: u32,
    pub inline_depth: u32,
    pub glsl: crate::glsl::State<'a>,
    pub hlsl: crate::hlsl::State<'a>,
}

impl<'a> Compiler<'a> {
    pub fn new(
        dialect: Dialect,
        stage: Stage,
        glsl: crate::glsl::State<'a>,
        hlsl: crate::hlsl::State<'a>,
    ) -> Self {
        Self {
            dialect,
            stage,
            module: Assembler::new(),
            scopes: alloc::vec![Scope::new()],
            functions: BTreeMap::new(),
            code: Code::default(),
            faults: Vec::new(),
            classes: BTreeMap::new(),
            interface: Vec::new(),
            built_ins: BTreeMap::new(),
            lengths: BTreeMap::new(),
            is_exact: false,
            structs: 0,
            inline_depth: 0,
            glsl,
            hlsl,
        }
    }

    /// Keeps what is wrong and goes on.
    pub fn note<T>(&mut self, result: Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(found) => {
                if self.faults.len() < MOST_FAULTS {
                    self.faults.push(found);
                }
                None
            }
        }
    }

    pub fn define(&mut self, name: &Name, symbol: Symbol) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.clone(), symbol);
        }
    }

    pub fn define_global(&mut self, name: &Name, operand: Operand) {
        self.scopes[0].insert(name.clone(), Symbol::Operand(operand));
    }

    pub fn symbol(&self, name: &str) -> Option<&Symbol> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    pub fn local_operand(&mut self, name: &str) -> Option<&mut Operand> {
        let symbol = self
            .scopes
            .iter_mut()
            .rev()
            .find_map(|scope| scope.get_mut(name))?;
        match symbol {
            Symbol::Operand(operand) => Some(operand),
            Symbol::Type(_) => None,
        }
    }

    /// The operand `name` stands for.
    pub fn named(&mut self, name: &Name, place: Place) -> Result<Operand> {
        if let Some(Symbol::Operand(operand)) = self.symbol(name) {
            let operand = operand.clone();
            self.use_operand(&operand);
            return Ok(operand);
        }
        let given = match self.dialect {
            Dialect::Glsl => crate::glsl::builtin::variable(self, name, place)?,
            Dialect::Hlsl => None,
        };
        match given {
            Some(operand) => Ok(operand),
            None => fault(place, alloc::format!("undeclared identifier '{name}'")),
        }
    }

    /// Does `work` where only the program's own names are known.
    pub fn outside<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> T {
        let inner = self.scopes.split_off(1);
        let result = work(self);
        self.scopes.truncate(1);
        self.scopes.extend(inner);
        result
    }

    pub fn resolve(&mut self, syntax: &TypeSyntax) -> Result<Type> {
        let of = match &syntax.name {
            TypeName::Struct(of) => self.resolve_struct(of)?,
            TypeName::Named(name) => match self.symbol(name) {
                Some(Symbol::Type(of)) => of.clone(),
                _ => {
                    let known = match self.dialect {
                        Dialect::Glsl => crate::glsl::types::named(name),
                        Dialect::Hlsl => {
                            crate::hlsl::types::named(self, name, &syntax.arguments, syntax.place)?
                        }
                    };
                    let known = match (known, self.dialect) {
                        (None, Dialect::Glsl) => crate::glsl::prelude::named(self, name)?,
                        (known, _) => known,
                    };
                    match known {
                        Some(of) => of,
                        None => {
                            return fault(syntax.place, alloc::format!("'{name}' is no type"));
                        }
                    }
                }
            },
        };
        self.arrayed(of, &syntax.dimensions)
    }

    /// `of` in arrays of these dimensions.
    pub fn arrayed(&mut self, mut of: Type, dimensions: &Dimensions) -> Result<Type> {
        for dimension in dimensions.iter().rev() {
            let length = match dimension {
                Some(length) => {
                    let known = self.known_number(length)?;
                    if known == 0 || known > MOST_LENGTH {
                        return fault(length.place, "an array can't have this length");
                    }
                    Some(known)
                }
                None => None,
            };
            of = Type::array(of, length);
        }
        Ok(of)
    }

    fn resolve_struct(&mut self, syntax: &Rc<StructSyntax>) -> Result<Type> {
        let mut members: Vec<Member> = Vec::new();
        let mut methods = Vec::new();
        for parent in &syntax.parents {
            match self.symbol(parent) {
                Some(Symbol::Type(Type::Struct(of))) => {
                    members.extend(of.members.iter().cloned());
                    methods.extend(of.methods.iter().cloned());
                }
                _ => {
                    let text = alloc::format!("'{parent}' is no struct");
                    return fault(syntax.place, text);
                }
            }
        }
        members.extend(self.members(&syntax.members)?);
        methods.extend(syntax.methods.iter().cloned());
        let of = self.new_struct(syntax.name.clone(), members, methods);
        self.define(&syntax.name, Symbol::Type(of.clone()));
        Ok(of)
    }

    pub fn new_struct(
        &mut self,
        name: Name,
        members: Vec<Member>,
        methods: Vec<Rc<FunctionSyntax>>,
    ) -> Type {
        self.structs += 1;
        Type::Struct(Rc::new(Struct {
            number: self.structs,
            name,
            members,
            methods,
        }))
    }

    pub fn members(&mut self, declarations: &[Declaration]) -> Result<Vec<Member>> {
        let mut members = Vec::new();
        for declaration in declarations {
            let of = self.resolve(&declaration.of)?;
            for name in &declaration.names {
                members.push(Member {
                    name: name.name.clone(),
                    of: self.arrayed(of.clone(), &name.dimensions)?,
                    marks: self.marks(&declaration.qualifiers, Some(name))?,
                });
            }
        }
        Ok(members)
    }

    /// What the qualifiers of a declaration and the notes after its name say.
    pub fn marks(&mut self, given: &Qualifiers, name: Option<&Declarator>) -> Result<Marks> {
        let mut layout = Vec::with_capacity(given.layout.len());
        for (word, value) in &given.layout {
            let number = match value {
                Some(value) => Some(self.known_number(value)?),
                None => None,
            };
            layout.push((word.clone(), number));
        }
        let mut words = given.words.clone();
        if self.hlsl.by_rows && !given.has("column_major") && self.dialect == Dialect::Hlsl {
            words.push(Rc::from("row_major"));
        }
        self.is_exact |= given.has("precise") || given.has("invariant");
        Ok(Marks {
            words,
            layout,
            semantic: name.and_then(|name| name.semantic.clone()),
            offset: name
                .and_then(|name| name.offset)
                .map(|offset| 16 * offset.number + 4 * offset.component),
        })
    }

    /// An operand of type `of` whose values `make` gives, each resource in it nothing yet.
    pub fn blank(
        &mut self,
        of: &Type,
        make: &mut dyn FnMut(&mut Self, &Type) -> Operand,
    ) -> Operand {
        if !of.has_objects() {
            return make(self, of);
        }
        let held = match of.innermost() {
            Type::Struct(inner) => Held::Parts(
                inner
                    .members
                    .iter()
                    .map(|member| {
                        let whole = of.around(member.of.clone());
                        self.blank(&whole, make)
                    })
                    .collect(),
            ),
            _ => Held::Nothing,
        };
        Operand {
            of: of.clone(),
            held,
        }
    }

    /// The value a variable of type `of` starts with; a length left open comes from it.
    pub fn initial(&mut self, name: &Declarator, of: &mut Type) -> Result<Option<Operand>> {
        let Some(expression) = &name.value else {
            return Ok(None);
        };
        let given = self.expression(expression)?;
        if let Type::Array(element, None) = of {
            let length = match (&given.of, &given.held) {
                (Type::Array(_, length), _) => *length,
                (_, Held::List(parts)) => {
                    let is_flat = element.numeric().is_none_or(|numeric| numeric.count() > 1)
                        && parts.iter().all(|part| part.of.count() == Some(1));
                    let count = crate::ir::number(parts.len());
                    let each = element.count().filter(|_| is_flat).unwrap_or(1);
                    Some(count / each.max(1))
                }
                _ => None,
            };
            *of = Type::Array(element.clone(), length);
        }
        self.convert(&given, of, expression.place).map(Some)
    }

    /// An operand for a constant: its value alone, or a variable nothing writes.
    pub fn constant_operand(&mut self, value: &Operand) -> Operand {
        let Some(known) = value.known() else {
            return value.clone();
        };
        if value.of.numeric().is_some() {
            return value.clone();
        }
        let known = known.clone();
        let first = Some(value.id());
        let id = self
            .module
            .variable(class::PRIVATE, value.of.clone(), None, first);
        Operand {
            of: value.of.clone(),
            held: Held::Place(Pointer {
                known: Some(known),
                is_fixed: true,
                ..Pointer::new(id)
            }),
        }
    }

    /// Declares the variables of a function, or HLSL's `static` ones and plain globals.
    pub fn declare_variables(&mut self, declaration: &Declaration, is_global: bool) -> Result<()> {
        let base = self.resolve(&declaration.of)?;
        let qualifiers = &declaration.qualifiers;
        let is_constant = qualifiers.has("const");
        for name in &declaration.names {
            let mut of = self.arrayed(base.clone(), &name.dimensions)?;
            self.marks(qualifiers, Some(name))?;
            if of == Type::Void {
                return fault(name.place, "a variable can't be void");
            }
            let is_static = is_global || qualifiers.has("static");
            let value = match is_static && !is_global {
                true => self.before_all(|compiler| compiler.initial(name, &mut of))?,
                false => self.initial(name, &mut of)?,
            };
            let operand = match value {
                Some(value) if value.of.has_objects() => value,
                Some(value) if is_constant && value.known().is_some() => {
                    self.constant_operand(&value)
                }
                value => {
                    let operand = self.blank(&of, &mut |compiler, of| match is_static {
                        true => {
                            let zero = compiler.zero_for(of);
                            let id =
                                compiler
                                    .module
                                    .variable(class::PRIVATE, of.clone(), None, zero);
                            Operand::place(of.clone(), id)
                        }
                        false => compiler.temporary(of),
                    });
                    if let Some(value) = value {
                        match is_static && !is_global {
                            true => self.before_all(|compiler| {
                                compiler.store(&operand, &value, name.place)
                            })?,
                            false => self.store(&operand, &value, name.place)?,
                        }
                    }
                    match (operand, is_constant) {
                        (
                            Operand {
                                of,
                                held: Held::Place(pointer),
                            },
                            true,
                        ) => Operand {
                            of,
                            held: Held::Place(Pointer {
                                is_fixed: true,
                                ..pointer
                            }),
                        },
                        (operand, _) => operand,
                    }
                }
            };
            self.define(&name.name, Symbol::Operand(operand));
        }
        Ok(())
    }

    /// HLSL's static variables start at zero.
    fn zero_for(&mut self, of: &Type) -> Option<Id> {
        let count = of.count().filter(|_| self.dialect == Dialect::Hlsl)?;
        Some(self.module.composite(of, &alloc::vec![0; count as usize]))
    }

    /// Writes code that runs before the program, from inside a function.
    pub fn before_all<T>(&mut self, work: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let before = core::mem::take(&mut self.hlsl.before);
        let settled = before.words.len();
        let own = core::mem::replace(&mut self.code, before);
        let result = work(self);
        let mut written = core::mem::replace(&mut self.code, own);
        let nested = core::mem::take(&mut self.hlsl.before);
        written.words.splice(settled..settled, nested.words);
        written.variables.extend(nested.variables);
        self.hlsl.before = written;
        result
    }

    fn formal(&mut self, given: &Parameter) -> Result<Formal> {
        let of = self.resolve(&given.of)?;
        let of = self.arrayed(of, &given.declarator.dimensions)?;
        let (is_in, is_out) = (given.qualifiers.has("in"), given.qualifiers.has("out"));
        let is_open = matches!(of, Type::Array(_, None));
        let direction = match (is_in, is_out, given.qualifiers.has("inout")) {
            _ if of.has_objects() || is_open => Direction::Reference,
            (_, _, true) | (true, true, _) => Direction::InOut,
            (_, true, _) => Direction::Out,
            _ => Direction::In,
        };
        Ok(Formal {
            name: given.declarator.name.clone(),
            of,
            direction,
            default: given.declarator.value.clone(),
        })
    }

    /// What a function takes and gives, without its body.
    pub fn signature(
        &mut self,
        syntax: &Rc<FunctionSyntax>,
        this: Option<Type>,
    ) -> Result<Function> {
        let result = self.resolve(&syntax.result)?;
        let mut parameters = Vec::with_capacity(syntax.parameters.len());
        for parameter in &syntax.parameters {
            parameters.push(self.formal(parameter)?);
        }
        let holds_objects =
            |of: &Type| matches!(of.innermost(), Type::Struct(_)) && of.has_objects();
        let is_inline = result.has_objects()
            || this.as_ref().is_some_and(holds_objects)
            || parameters.iter().any(|formal| match self.dialect {
                Dialect::Glsl => holds_objects(&formal.of),
                Dialect::Hlsl => formal.of.has_objects(),
            });
        self.is_exact |= syntax.qualifiers.has("precise");
        Ok(Function {
            name: syntax.name.clone(),
            id: self.module.id(),
            result,
            parameters,
            this,
            is_inline,
            syntax: syntax.clone(),
        })
    }

    /// Declares a function, and writes it when it has its body here.
    pub fn declare_function(&mut self, syntax: &Rc<FunctionSyntax>) -> Result<()> {
        let mut function = self.signature(syntax, None)?;
        let known = self.functions.entry(syntax.name.clone()).or_default();
        let before = known.iter().position(|before| {
            before.parameters.len() == function.parameters.len()
                && before
                    .parameters
                    .iter()
                    .zip(&function.parameters)
                    .all(|(a, b)| a.of.is_like(&b.of))
        });
        let has_body = syntax.body.is_some();
        match before {
            Some(at) => {
                if !has_body {
                    return Ok(());
                }
                if known[at].syntax.body.is_some() && !Rc::ptr_eq(&known[at].syntax, syntax) {
                    let text = alloc::format!("'{}' has a body already", syntax.name);
                    return fault(syntax.place, text);
                }
                function.id = known[at].id;
                for (own, before) in function.parameters.iter_mut().zip(&known[at].parameters) {
                    if own.default.is_none() {
                        own.default.clone_from(&before.default);
                    }
                }
                known[at] = Rc::new(function);
            }
            None => known.push(Rc::new(function)),
        }
        if !has_body {
            return Ok(());
        }
        let index = before.unwrap_or(known.len() - 1);
        let function = known[index].clone();
        match function.is_inline || self.dialect == Dialect::Hlsl {
            true => Ok(()),
            false => self.write_function(&function),
        }
    }

    /// Writes an HLSL function when it is first called: what nothing calls may be wrong for
    /// the stage.
    fn write_when_called(&mut self, function: &Rc<Function>, place: Place) -> Result<()> {
        if function.syntax.body.is_none() {
            return fault(place, alloc::format!("'{}' has no body", function.name));
        }
        if self.hlsl.writing.contains(&function.id) {
            return fault(place, "a function can't call itself");
        }
        if function.is_inline || !self.hlsl.written.insert(function.id) {
            return Ok(());
        }
        self.hlsl.writing.push(function.id);
        let done = self.write_function(function);
        self.hlsl.writing.pop();
        done
    }

    /// Writes a function's instructions.
    pub fn write_function(&mut self, function: &Rc<Function>) -> Result<()> {
        let own = Code {
            function: function.id,
            result: Some(function.result.clone()),
            ..Code::default()
        };
        let outer = core::mem::replace(&mut self.code, own);
        let result = self.module.type_of(&function.result, None);
        let mut head = Vec::new();
        put(&mut head, 54, &[result, function.id, 0, result]);
        let done = self.outside(|compiler| compiler.function_body(function, &mut head));
        if !self.code.is_ended {
            match function.result {
                Type::Void => self.effect(253, &[]),
                _ => {
                    let nothing = self.module.undefined(&function.result);
                    self.effect(254, &[nothing]);
                }
            }
        }
        let code = core::mem::replace(&mut self.code, outer);
        let label = self.module.id();
        put(&mut head, 248, &[label]);
        head.extend(code.variables);
        head.extend(code.words);
        put(&mut head, 56, &[]);
        self.module.add_function(&head);
        done
    }

    fn function_body(&mut self, function: &Rc<Function>, head: &mut Vec<u32>) -> Result<()> {
        self.scopes.push(Scope::new());
        if let Some(this) = &function.this {
            let id = self.parameter(this, head);
            self.define_this(&Operand::place(this.clone(), id));
        }
        for formal in &function.parameters {
            let id = self.parameter(&formal.of, head);
            let operand = match formal.direction {
                Direction::In => {
                    let copy = self.temporary(&formal.of);
                    self.effect(code::STORE, &[copy.id(), id]);
                    copy
                }
                _ => Operand::place(formal.of.clone(), id),
            };
            self.define(&formal.name, Symbol::Operand(operand));
        }
        self.scopes.push(Scope::new());
        let body = function.syntax.body.as_deref().unwrap_or(&[]);
        self.statements(body);
        Ok(())
    }

    fn parameter(&mut self, of: &Type, head: &mut Vec<u32>) -> Id {
        let of = match of {
            Type::Array(_, None) => self.module.void(),
            _ => self.module.type_of(of, None),
        };
        let id = self.module.id();
        put(head, 55, &[of, id]);
        id
    }

    /// Makes the members of `this` known by their names.
    fn define_this(&mut self, this: &Operand) {
        if let Type::Struct(of) = &this.of {
            for member in &of.members {
                if let Ok(operand) = self.member(this, &member.name, Place::default()) {
                    self.define(&member.name, Symbol::Operand(operand));
                }
            }
        }
        self.define(&Rc::from("this"), Symbol::Operand(this.clone()));
    }

    /// The function called `name` that takes these arguments best.
    pub fn best(
        functions: &[Rc<Function>],
        arguments: &[Operand],
        dialect: Dialect,
    ) -> Option<usize> {
        functions
            .iter()
            .enumerate()
            .filter_map(|(at, function)| {
                let least = function
                    .parameters
                    .iter()
                    .filter(|formal| formal.default.is_none())
                    .count();
                if arguments.len() < least || arguments.len() > function.parameters.len() {
                    return None;
                }
                let mut cost = 0;
                for (formal, argument) in function.parameters.iter().zip(arguments) {
                    let (from, to) = match formal.direction {
                        Direction::Out => (&formal.of, &argument.of),
                        _ => (&argument.of, &formal.of),
                    };
                    cost += match argument.held {
                        Held::List(_) => 0,
                        _ => distance(dialect, from, to)?,
                    };
                }
                Some((cost, at))
            })
            .min()
            .map(|(_, at)| at)
    }

    /// Calls what `name` stands for: a function of the program or one of the language's.
    pub fn call_named(
        &mut self,
        name: &Name,
        arguments: Vec<Operand>,
        place: Place,
    ) -> Result<Operand> {
        let arguments: Vec<Operand> = arguments
            .iter()
            .map(|argument| self.opened(argument))
            .collect();
        if let Some(of) = self.this_type()
            && of.methods.iter().any(|method| method.name == *name)
            && let Some(this) = self.local_operand("this").cloned()
        {
            return self.call_method(&this, name, arguments, place);
        }
        if let Some(functions) = self.functions.get(name)
            && let Some(at) = Self::best(functions, &arguments, self.dialect)
        {
            let function = functions[at].clone();
            return self.call(&function, None, arguments, place);
        }
        let given = match self.dialect {
            Dialect::Glsl => crate::glsl::functions::call(self, name, &arguments, place)?,
            Dialect::Hlsl => crate::hlsl::functions::call(self, name, &arguments, place)?,
        };
        if let Some(result) = given {
            return Ok(result);
        }
        let said: Vec<_> = arguments
            .iter()
            .map(|argument| argument.of.said())
            .collect();
        let text = alloc::format!("no function '{name}' takes ({})", said.join(", "));
        fault(place, text)
    }

    fn this_type(&self) -> Option<Rc<Struct>> {
        match self.symbol("this") {
            Some(Symbol::Operand(Operand {
                of: Type::Struct(of),
                ..
            })) => Some(of.clone()),
            _ => None,
        }
    }

    pub fn call_method(
        &mut self,
        object: &Operand,
        name: &Name,
        arguments: Vec<Operand>,
        place: Place,
    ) -> Result<Operand> {
        if let (Type::Array(_, length), "length") = (&object.of, &**name) {
            return self.array_length(object, *length, place);
        }
        let object = self.opened(object);
        let Type::Struct(of) = &object.of else {
            return match self.dialect {
                Dialect::Glsl => match (object.of.numeric(), &**name) {
                    (Some(numeric), "length") => {
                        use super::types::Shape;
                        let count = match numeric.shape {
                            Shape::Scalar => 1,
                            Shape::Vector(count) => count,
                            Shape::Matrix { vectors, .. } => vectors,
                        };
                        Ok(self.integer(count.into()))
                    }
                    _ => fault(place, alloc::format!("nothing here is called '{name}'")),
                },
                Dialect::Hlsl => crate::hlsl::methods::call(self, &object, name, &arguments, place),
            };
        };
        let mut functions = Vec::new();
        for method in of.methods.iter().filter(|method| method.name == *name) {
            let key: Name = Rc::from(alloc::format!("{}.{}", of.number, name));
            let written = self.functions.get(&key).and_then(|written| {
                written
                    .iter()
                    .find(|written| Rc::ptr_eq(&written.syntax, method))
                    .cloned()
            });
            functions.push(match written {
                Some(function) => function,
                None => {
                    let this = object.of.clone();
                    let function =
                        self.outside(|compiler| compiler.signature(method, Some(this)))?;
                    let function = Rc::new(function);
                    self.functions
                        .entry(key)
                        .or_default()
                        .push(function.clone());
                    function
                }
            });
        }
        match Self::best(&functions, &arguments, self.dialect) {
            Some(at) => {
                let function = functions[at].clone();
                self.call(&function, Some(&object), arguments, place)
            }
            None => fault(
                place,
                alloc::format!("'{}' has no '{name}' that takes this", of.name),
            ),
        }
    }

    fn array_length(
        &mut self,
        array: &Operand,
        length: Option<u32>,
        place: Place,
    ) -> Result<Operand> {
        if let Some(length) = length {
            return Ok(self.integer(length as i32));
        }
        if let Some((block, member)) = self.glsl.open_arrays.get(&array.id()).copied() {
            let of = Type::scalar(Scalar::Int);
            return Ok(self.emitted(68, of, &[block, member]));
        }
        fault(place, "the length of this array isn't known")
    }

    /// Calls a function of the program.
    pub fn call(
        &mut self,
        function: &Rc<Function>,
        this: Option<&Operand>,
        mut arguments: Vec<Operand>,
        place: Place,
    ) -> Result<Operand> {
        for formal in &function.parameters[arguments.len()..] {
            if let Some(default) = &formal.default {
                arguments.push(self.expression(default)?);
            }
        }
        if self.dialect == Dialect::Hlsl {
            self.write_when_called(function, place)?;
        }
        self.glsl.called(self.code.function, function.id, place);
        if function.is_inline {
            return self.write_here(function, this, &arguments, place);
        }
        let mut ids = alloc::vec![function.id];
        let mut backs = Vec::new();
        if let Some(this) = this {
            let copy = self.temporary(&this.of);
            let value = self.load(this, place)?;
            self.store(&copy, &value, place)?;
            ids.push(copy.id());
            if this.is_writable() {
                backs.push((copy, this.clone()));
            }
        }
        for (formal, argument) in function.parameters.iter().zip(&arguments) {
            let id = match formal.direction {
                Direction::In => self.convert(argument, &formal.of, place)?.id(),
                Direction::Reference => match argument.held {
                    Held::Place(_) => argument.id(),
                    _ => return fault(place, "this needs a resource by its name"),
                },
                Direction::Out | Direction::InOut => {
                    let copy = self.temporary(&formal.of);
                    if formal.direction == Direction::InOut {
                        let value = self.convert(argument, &formal.of, place)?;
                        self.store(&copy, &value, place)?;
                    }
                    let id = copy.id();
                    backs.push((copy, argument.clone()));
                    id
                }
            };
            ids.push(id);
        }
        let result = self.emitted(code::FUNCTION_CALL, function.result.clone(), &ids);
        for (copy, target) in backs {
            let value = self.load(&copy, place)?;
            let value = self.convert(&value, &target.of, place)?;
            self.store(&target, &value, place)?;
        }
        Ok(result)
    }

    /// Writes a function's code where it is called.
    fn write_here(
        &mut self,
        function: &Rc<Function>,
        this: Option<&Operand>,
        arguments: &[Operand],
        place: Place,
    ) -> Result<Operand> {
        if self.inline_depth >= MOST_INLINE {
            return fault(place, "functions with resources call each other too deep");
        }
        let mut given = Scope::new();
        let mut backs = Vec::new();
        for (formal, argument) in function.parameters.iter().zip(arguments) {
            let is_out = matches!(formal.direction, Direction::Out | Direction::InOut);
            let operand = match (formal.direction, argument.of.has_objects()) {
                (_, true) => self.own_copy(argument, place)?,
                _ if is_out && argument.of == formal.of => argument.clone(),
                (direction, _) if is_out => {
                    let copy = self.temporary(&formal.of);
                    if direction == Direction::InOut {
                        let value = self.convert(argument, &formal.of, place)?;
                        self.store(&copy, &value, place)?;
                    }
                    backs.push((copy.clone(), argument.clone()));
                    copy
                }
                _ => {
                    let value = self.convert(argument, &formal.of, place)?;
                    let copy = self.temporary(&formal.of);
                    self.store(&copy, &value, place)?;
                    copy
                }
            };
            given.insert(formal.name.clone(), Symbol::Operand(operand));
        }
        let result = self.run_here(function, this, given, place)?;
        for (copy, target) in backs {
            let value = self.convert(&copy, &target.of, place)?;
            self.store(&target, &value, place)?;
        }
        Ok(result)
    }

    /// Writes a function's code here, its parameters standing for what `given` says.
    pub fn run_here(
        &mut self,
        function: &Rc<Function>,
        this: Option<&Operand>,
        given: BTreeMap<Name, Symbol>,
        place: Place,
    ) -> Result<Operand> {
        let after = self.module.id();
        let target = match &function.result {
            of if of.has_objects() => None,
            Type::Void => Some(Operand::nothing()),
            of => Some(self.temporary(of)),
        };
        self.inline_depth += 1;
        let outer = self.code.inlined.replace(Inlined {
            target: target.clone().map(|target| (target, after)),
            ..Inlined::default()
        });
        self.outside(|compiler| {
            compiler.scopes.push(Scope::new());
            if let Some(this) = this {
                compiler.define_this(this);
            }
            compiler.scopes.push(given);
            compiler.scopes.push(Scope::new());
            let body = function.syntax.body.as_deref().unwrap_or(&[]);
            compiler.statements(body);
        });
        let inlined = core::mem::replace(&mut self.code.inlined, outer);
        self.inline_depth -= 1;
        if let Some(target) = target {
            self.label(after);
            return match target.of {
                Type::Void => Ok(target),
                _ => self.load(&target, place),
            };
        }
        match inlined.and_then(|inlined| inlined.value) {
            Some(value) => self.convert(&value, &function.result, place),
            None => fault(place, "a function that gives resources has to end in them"),
        }
    }

    /// The same resources, with copies of the values beside them.
    fn own_copy(&mut self, given: &Operand, place: Place) -> Result<Operand> {
        let Held::Parts(parts) = &given.held else {
            return Ok(given.clone());
        };
        let mut copies = Vec::with_capacity(parts.len());
        for part in parts {
            copies.push(match part.of.has_objects() {
                true => self.own_copy(part, place)?,
                false => {
                    let value = self.load(part, place)?;
                    let copy = self.temporary(&part.of);
                    self.store(&copy, &value, place)?;
                    copy
                }
            });
        }
        Ok(Operand {
            of: given.of.clone(),
            held: Held::Parts(copies),
        })
    }

    /// Writes the entry point: what runs first, `body`, and the end.
    pub fn write_entry(&mut self, body: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let done = body(self);
        if !self.code.is_ended {
            self.effect(253, &[]);
        }
        let code = core::mem::take(&mut self.code);
        let before = core::mem::take(&mut self.hlsl.before);
        let void = self.module.void();
        let label = self.module.id();
        let mut words = Vec::new();
        put(&mut words, 54, &[void, self.module.entry, 0, void]);
        put(&mut words, 248, &[label]);
        for part in [before.variables, code.variables, before.words, code.words] {
            words.extend(part);
        }
        put(&mut words, 56, &[]);
        self.module.add_function(&words);
        done
    }

    /// The variable of the pipeline's own value `number`, declared when it is first used.
    pub fn built_in(
        &mut self,
        number: u32,
        of: Type,
        is_output: bool,
        decorations: &[u32],
    ) -> Operand {
        if let Some(operand) = self.built_ins.get(&(number, is_output)) {
            return operand.clone();
        }
        let class = match is_output {
            true => class::OUTPUT,
            false => class::INPUT,
        };
        let id = self.module.variable(class, of.clone(), None, None);
        self.module.decorate(id, decoration::BUILT_IN, &[number]);
        for &kind in decorations {
            self.module.decorate(id, kind, &[]);
        }
        self.interface.push(id);
        let operand = match is_output {
            true => Operand::place(of, id),
            false => Operand::fixed(of, id),
        };
        self.built_ins.insert((number, is_output), operand.clone());
        operand
    }

    /// The module's words.
    pub fn finish(mut self) -> Vec<u32> {
        self.interface.sort_unstable();
        self.interface.dedup();
        self.module.finish(self.stage, &self.interface)
    }
}
