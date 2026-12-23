//! The parser of both languages.

use super::token::{Kind, Number, Token, number};
use super::tree::{
    Attribute, BlockSyntax, Declaration, Declarator, Dimensions, Expression, ExpressionKind,
    FunctionSyntax, Item, Loop, Name, Parameter, Qualifiers, Register, Semantic, Statement,
    StatementKind, StructSyntax, TypeArgument, TypeName, TypeSyntax,
};
use super::{Dialect, Place, Result, fault};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;

const MOST_DEPTH: u32 = 160;
/// How strongly the comma binds, and an assignment.
const SEQUENCE: u8 = 0;
const ASSIGNMENT: u8 = 1;
const CHOICE: u8 = 2;

/// Words that are always qualifiers.
const GLSL_QUALIFIERS: [&str; 24] = [
    "const",
    "in",
    "out",
    "inout",
    "uniform",
    "attribute",
    "varying",
    "highp",
    "mediump",
    "lowp",
    "invariant",
    "centroid",
    "coherent",
    "volatile",
    "restrict",
    "readonly",
    "writeonly",
    "flat",
    "smooth",
    "noperspective",
    "sample",
    "patch",
    "precise",
    "buffer",
];
const HLSL_QUALIFIERS: [&str; 31] = [
    "const",
    "in",
    "out",
    "inout",
    "uniform",
    "static",
    "extern",
    "inline",
    "export",
    "volatile",
    "row_major",
    "column_major",
    "precise",
    "groupshared",
    "shared",
    "nointerpolation",
    "linear",
    "centroid",
    "noperspective",
    "sample",
    "globallycoherent",
    "snorm",
    "unorm",
    "triangle",
    "line",
    "point",
    "lineadj",
    "triangleadj",
    "packoffset",
    "nodiscard",
    "varying",
];
/// Those that were names once, or still may be: they count only before another word.
const SOFT_QUALIFIERS: [&str; 18] = [
    "flat",
    "smooth",
    "noperspective",
    "sample",
    "patch",
    "precise",
    "buffer",
    "shared",
    "centroid",
    "linear",
    "triangle",
    "line",
    "point",
    "lineadj",
    "triangleadj",
    "varying",
    "attribute",
    "export",
];

/// What a parsed source has, in order.
pub(crate) struct Parser {
    dialect: Dialect,
    tokens: Vec<Token>,
    at: usize,
    depth: u32,
    /// What each name means in each scope: whether it is a type.
    scopes: Vec<BTreeMap<Name, bool>>,
    items: Vec<Item>,
    /// The namespaces around what is being read, each with `::` after it.
    prefix: alloc::string::String,
    unnamed: u32,
}

/// The items of a source.
pub(crate) fn parse(dialect: Dialect, tokens: Vec<Token>) -> Result<Vec<Item>> {
    let mut parser = Parser {
        dialect,
        tokens,
        at: 0,
        depth: 0,
        scopes: alloc::vec![BTreeMap::new()],
        items: Vec::new(),
        prefix: alloc::string::String::new(),
        unnamed: 0,
    };
    while parser.at < parser.tokens.len() {
        parser.item()?;
    }
    Ok(parser.items)
}

/// How strongly an operation with two sides binds.
fn strength(mark: &str) -> Option<u8> {
    Some(match mark {
        "||" => 3,
        "^^" => 4,
        "&&" => 5,
        "|" => 6,
        "^" => 7,
        "&" => 8,
        "==" | "!=" => 9,
        "<" | ">" | "<=" | ">=" => 10,
        "<<" | ">>" => 11,
        "+" | "-" => 12,
        "*" | "/" | "%" => 13,
        _ => return None,
    })
}

/// The operation an assignment does first, `None` for `=` alone.
fn assigned(mark: &str) -> Option<Option<&'static str>> {
    Some(match mark {
        "=" => None,
        "+=" => Some("+"),
        "-=" => Some("-"),
        "*=" => Some("*"),
        "/=" => Some("/"),
        "%=" => Some("%"),
        "&=" => Some("&"),
        "|=" => Some("|"),
        "^=" => Some("^"),
        "<<=" => Some("<<"),
        ">>=" => Some(">>"),
        _ => return None,
    })
}

/// `TEXCOORD12` as its name and its number.
pub(crate) fn split_number(word: &str) -> (&str, u32) {
    let name = word.trim_end_matches(|character: char| character.is_ascii_digit());
    (name, word[name.len()..].parse().unwrap_or(0))
}

impl Parser {
    fn place(&self) -> Place {
        let last = self.tokens.len().saturating_sub(1);
        self.tokens
            .get(self.at.min(last))
            .map_or(Place::default(), |token| token.place)
    }

    fn wrong<T>(&self, wanted: &str) -> Result<T> {
        let found = match self.tokens.get(self.at) {
            Some(token) => token.spelled(),
            None => "the end".into(),
        };
        fault(
            self.place(),
            alloc::format!("syntax error: '{found}' where {wanted} belongs"),
        )
    }

    fn is_at(&self, further: usize, mark: &str) -> bool {
        self.tokens
            .get(self.at + further)
            .is_some_and(|token| token.is(mark))
    }

    fn is(&self, mark: &str) -> bool {
        self.is_at(0, mark)
    }

    fn take(&mut self, mark: &str) -> bool {
        let is_there = self.is(mark);
        self.at += usize::from(is_there);
        is_there
    }

    fn expect(&mut self, mark: &str) -> Result<()> {
        match self.take(mark) {
            true => Ok(()),
            false => self.wrong(&alloc::format!("'{mark}'")),
        }
    }

    fn name_at(&self, further: usize) -> Option<&Name> {
        self.tokens.get(self.at + further)?.name()
    }

    fn is_word(&self, word: &str) -> bool {
        self.name_at(0).is_some_and(|name| &**name == word)
    }

    fn take_word(&mut self, word: &str) -> bool {
        let is_there = self.is_word(word);
        self.at += usize::from(is_there);
        is_there
    }

    fn name(&mut self) -> Result<Name> {
        match self.name_at(0).cloned() {
            Some(name) => {
                self.at += 1;
                Ok(name)
            }
            None => self.wrong("a name"),
        }
    }

    /// Goes past everything up to the bracket that closes the one just taken.
    fn skip_to(&mut self, open: &str, close: &str) -> Result<()> {
        let mut depth = 1;
        while depth > 0 {
            if self.at >= self.tokens.len() {
                return self.wrong(&alloc::format!("'{close}'"));
            }
            depth += u32::from(self.is(open));
            depth -= u32::from(self.is(close));
            self.at += 1;
        }
        Ok(())
    }

    fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.depth += 1;
        if self.depth > MOST_DEPTH {
            return fault(self.place(), "this is nested too deep");
        }
        let result = read(self);
        self.depth -= 1;
        result
    }

    fn know(&mut self, name: &Name, is_type: bool) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.clone(), is_type);
        }
    }

    fn is_type_name(&self, name: &str) -> bool {
        let known = self.scopes.iter().rev().find_map(|scope| scope.get(name));
        match known {
            Some(&is_type) => is_type,
            None => match self.dialect {
                Dialect::Glsl => {
                    crate::glsl::types::named(name).is_some() || crate::glsl::prelude::is_type(name)
                }
                Dialect::Hlsl => crate::hlsl::types::is_type(name),
            },
        }
    }

    /// The name at `further` with the namespaces before it, and where it ends.
    fn path_at(&self, further: usize) -> Option<(Name, usize)> {
        let mut at = further + usize::from(self.is_at(further, "::"));
        let mut path = alloc::string::String::from(&**self.name_at(at)?);
        at += 1;
        while self.is_at(at, "::")
            && let Some(name) = self.name_at(at + 1)
        {
            path.push_str("::");
            path.push_str(name);
            at += 2;
        }
        Some((self.found_in_namespace(&path), at))
    }

    /// `name` as the innermost namespace around that has it calls it.
    fn found_in_namespace(&self, name: &str) -> Name {
        let mut prefix = &*self.prefix;
        while !prefix.is_empty() {
            let whole = alloc::format!("{prefix}{name}");
            if self.scopes.iter().any(|scope| scope.contains_key(&*whole)) {
                return Rc::from(whole);
            }
            let outer = prefix.trim_end_matches("::");
            prefix = &prefix[..outer.rfind("::").map_or(0, |at| at + 2)];
        }
        Rc::from(name)
    }

    fn global_name(&self, name: Name) -> Name {
        match self.prefix.is_empty() || self.scopes.len() > 1 {
            true => name,
            false => Rc::from(alloc::format!("{}{name}", self.prefix)),
        }
    }

    fn is_qualifier(&self) -> bool {
        let Some(word) = self.name_at(0) else {
            return false;
        };
        let words: &[&str] = match self.dialect {
            Dialect::Glsl => match &**word {
                "layout" => return self.is_at(1, "("),
                "shared" | "subroutine" => {
                    return self.is_at(1, "(") || self.name_at(1).is_some();
                }
                _ => &GLSL_QUALIFIERS,
            },
            Dialect::Hlsl => &HLSL_QUALIFIERS,
        };
        words.contains(&&**word)
            && (!SOFT_QUALIFIERS.contains(&&**word)
                || self.name_at(1).is_some()
                || &**word == "buffer" && self.is_at(1, ";"))
    }

    fn qualifiers(&mut self) -> Result<Qualifiers> {
        let mut qualifiers = Qualifiers::default();
        while self.is_qualifier() {
            let word = self.name()?;
            match &*word {
                "layout" => {
                    self.expect("(")?;
                    while !self.take(")") {
                        let name = self.name()?;
                        let value = match self.take("=") {
                            true => Some(self.expression(CHOICE)?),
                            false => None,
                        };
                        qualifiers.layout.push((name, value));
                        if !self.take(",") && !self.is(")") {
                            return self.wrong("','");
                        }
                    }
                    continue;
                }
                "subroutine" if self.take("(") => {
                    while !self.take(")") {
                        qualifiers.subroutines.push(self.name()?);
                        self.take(",");
                    }
                }
                _ => {}
            }
            qualifiers.words.push(word);
        }
        Ok(qualifiers)
    }

    fn dimensions(&mut self) -> Result<Dimensions> {
        let mut dimensions = Vec::new();
        while self.take("[") {
            if self.take("]") {
                dimensions.push(None);
                continue;
            }
            dimensions.push(Some(self.expression(SEQUENCE)?));
            self.expect("]")?;
        }
        Ok(dimensions)
    }

    /// Whether a type starts here.
    fn is_type(&self) -> bool {
        match self.path_at(0) {
            Some((name, _)) => matches!(&*name, "struct" | "class") || self.is_type_name(&name),
            None => false,
        }
    }

    fn type_syntax(&mut self) -> Result<TypeSyntax> {
        let place = self.place();
        let mut arguments = Vec::new();
        let is_named_struct = self.is_word("struct")
            && self.name_at(1).is_some()
            && !self.is_at(2, "{")
            && !self.is_at(2, ":");
        self.at += usize::from(is_named_struct);
        let is_class = self.is_word("class") && (self.is_at(2, "{") || self.is_at(2, ":"));
        let name = if self.is_word("struct") || is_class {
            TypeName::Struct(self.struct_syntax()?)
        } else {
            let Some((name, end)) = self.path_at(0) else {
                return self.wrong("a type");
            };
            if !self.is_type_name(&name) {
                return fault(place, alloc::format!("'{name}' is no type"));
            }
            self.at += end;
            let is_unsigned = &*name == "unsigned";
            let name = match (is_unsigned, self.name_at(0)) {
                (true, Some(_)) => {
                    let inner = self.name()?;
                    match &*inner {
                        "int" => Rc::from("uint"),
                        _ => Rc::from(alloc::format!("u{inner}")),
                    }
                }
                _ => name,
            };
            if self.dialect == Dialect::Hlsl && self.take("<") {
                while !self.take_closing_angle() {
                    arguments.push(match self.is_type() || self.is_qualifier() {
                        true => {
                            self.qualifiers()?;
                            TypeArgument::Type(self.type_syntax()?)
                        }
                        false => TypeArgument::Number(self.expression(11)?),
                    });
                    self.take(",");
                }
            }
            TypeName::Named(name)
        };
        let dimensions = match self.dialect {
            Dialect::Glsl => self.dimensions()?,
            Dialect::Hlsl => Vec::new(),
        };
        Ok(TypeSyntax {
            place,
            name,
            arguments,
            dimensions,
        })
    }

    /// Takes one `>`, also from the front of a `>>`.
    fn take_closing_angle(&mut self) -> bool {
        if self.take(">") {
            return true;
        }
        let at = self.at;
        match self.tokens.get_mut(at) {
            Some(token) if token.is(">>") => {
                token.kind = Kind::Mark(">");
                true
            }
            _ => false,
        }
    }

    fn struct_syntax(&mut self) -> Result<Rc<StructSyntax>> {
        let place = self.place();
        self.at += 1;
        let name = match self.name_at(0) {
            Some(_) => {
                let name = self.name()?;
                self.global_name(name)
            }
            None => {
                self.unnamed += 1;
                Rc::from(alloc::format!("struct#{}", self.unnamed))
            }
        };
        self.know(&name, true);
        let mut parents = Vec::new();
        if self.take(":") {
            while !self.is("{") {
                parents.push(self.name()?);
                self.take(",");
            }
        }
        self.expect("{")?;
        let mut members = Vec::new();
        let mut methods = Vec::new();
        while !self.take("}") {
            if self.take(";") {
                continue;
            }
            let start = self.place();
            let attributes = self.attributes()?;
            let qualifiers = Rc::new(self.qualifiers()?);
            let of = self.type_syntax()?;
            if self.name_at(0).is_some() && self.is_at(1, "(") {
                let function = self.function(start, qualifiers, attributes, of, false)?;
                methods.push(Rc::new(function));
                continue;
            }
            members.push(self.declarators(start, qualifiers, of, false)?);
        }
        Ok(Rc::new(StructSyntax {
            place,
            name,
            parents,
            members,
            methods,
        }))
    }

    fn register(&mut self) -> Result<Register> {
        self.expect("(")?;
        let mut register = Register {
            letter: 0,
            number: 0,
            component: 0,
            space: 0,
        };
        while !self.take(")") {
            let word = self.name()?;
            let (name, number) = split_number(&word);
            match name {
                "space" => register.space = number,
                _ if name.len() == 1 => {
                    register.letter = name.as_bytes()[0].to_ascii_lowercase();
                    register.number = number;
                }
                _ => {}
            }
            if self.take("[") {
                if let Kind::Number(text) = &self.tokens[self.at.min(self.tokens.len() - 1)].kind {
                    register.number += text.parse::<u32>().unwrap_or(0);
                }
                self.at += 1;
                self.expect("]")?;
            }
            if self.take(".") {
                let part = self.name()?;
                let first = part.as_bytes()[0];
                register.component = match first {
                    b'y' | b'g' => 1,
                    b'z' | b'b' => 2,
                    b'w' | b'a' => 3,
                    _ => 0,
                };
            }
            if !self.take(",") && !self.is(")") {
                return self.wrong("','");
            }
        }
        Ok(register)
    }

    /// What follows a name in HLSL: its semantic, register and place in its buffer.
    fn annotations(&mut self, declarator: &mut Declarator) -> Result<()> {
        while self.take(":") {
            match self.name_at(0).map(|name| &**name) {
                Some("register") => {
                    self.at += 1;
                    declarator.register = Some(self.register()?);
                }
                Some("packoffset") => {
                    self.at += 1;
                    declarator.offset = Some(self.register()?);
                }
                _ => {
                    let word = self.name()?;
                    let (name, index) = split_number(&word);
                    declarator.semantic = Some(Semantic {
                        name: Rc::from(name.to_ascii_uppercase()),
                        index,
                    });
                }
            }
        }
        if self.is("<") {
            self.at += 1;
            while !self.take(">") {
                if self.at >= self.tokens.len() {
                    return self.wrong("'>'");
                }
                self.at += 1;
            }
        }
        Ok(())
    }

    fn declarator(&mut self, is_variable: bool) -> Result<Declarator> {
        let place = self.place();
        let name = self.name()?;
        let name = match is_variable {
            true => {
                let name = self.global_name(name);
                self.know(&name, false);
                name
            }
            false => name,
        };
        let mut declarator = Declarator {
            place,
            name,
            dimensions: self.dimensions()?,
            semantic: None,
            register: None,
            offset: None,
            value: None,
        };
        if self.dialect == Dialect::Hlsl {
            self.annotations(&mut declarator)?;
        }
        if self.take("=") {
            if self.take_word("sampler_state") {
                self.expect("{")?;
                self.skip_to("{", "}")?;
            } else {
                declarator.value = Some(self.initial()?);
            }
        } else if self.dialect == Dialect::Hlsl && self.take("{") {
            self.skip_to("{", "}")?;
        }
        Ok(declarator)
    }

    /// An initial value: an expression, or a list of them in braces.
    fn initial(&mut self) -> Result<Expression> {
        let place = self.place();
        if !self.take("{") {
            return self.expression(ASSIGNMENT);
        }
        let mut parts = Vec::new();
        while !self.take("}") {
            let part = self.deeper(Self::initial)?;
            parts.push(part);
            if !self.take(",") && !self.is("}") {
                return self.wrong("','");
            }
        }
        Ok(Expression {
            place,
            kind: ExpressionKind::List(parts),
        })
    }

    fn declarators(
        &mut self,
        place: Place,
        qualifiers: Rc<Qualifiers>,
        of: TypeSyntax,
        are_variables: bool,
    ) -> Result<Declaration> {
        let mut names = Vec::new();
        while !self.take(";") {
            names.push(self.declarator(are_variables)?);
            if !self.take(",") && !self.is(";") {
                return self.wrong("';'");
            }
        }
        Ok(Declaration {
            place,
            qualifiers,
            of,
            names,
        })
    }

    fn attributes(&mut self) -> Result<Vec<Attribute>> {
        let mut attributes = Vec::new();
        while self.dialect == Dialect::Hlsl && self.is("[") {
            self.at += 1;
            let is_double = self.take("[");
            let (name, end) = match self.path_at(0) {
                Some(path) => path,
                None => return self.wrong("an attribute"),
            };
            self.at += end;
            let arguments = match self.take("(") {
                true => self.arguments()?,
                false => Vec::new(),
            };
            attributes.push(Attribute {
                name: Rc::from(name.to_ascii_lowercase()),
                arguments,
            });
            self.expect("]")?;
            if is_double {
                self.expect("]")?;
            }
        }
        Ok(attributes)
    }

    fn function(
        &mut self,
        place: Place,
        qualifiers: Rc<Qualifiers>,
        attributes: Vec<Attribute>,
        result: TypeSyntax,
        is_global: bool,
    ) -> Result<FunctionSyntax> {
        let mut name = self.name()?;
        if is_global {
            name = self.global_name(name);
            let is_type = qualifiers.has("subroutine") && qualifiers.subroutines.is_empty();
            self.know(&name, is_type);
        }
        self.expect("(")?;
        self.scopes.push(BTreeMap::new());
        let mut parameters = Vec::new();
        while !self.take(")") {
            if self.is_word("void") && self.is_at(1, ")") {
                self.at += 1;
                continue;
            }
            let start = self.place();
            let qualifiers = Rc::new(self.qualifiers()?);
            let of = self.type_syntax()?;
            let declarator = match self.name_at(0) {
                Some(_) => self.declarator(true)?,
                None => Declarator {
                    place: start,
                    name: Rc::from(""),
                    dimensions: self.dimensions()?,
                    semantic: None,
                    register: None,
                    offset: None,
                    value: None,
                },
            };
            parameters.push(Parameter {
                qualifiers,
                of,
                declarator,
            });
            if !self.take(",") && !self.is(")") {
                return self.wrong("','");
            }
        }
        let mut semantic = None;
        while self.take(":") {
            if self.take_word("register") {
                self.register()?;
                continue;
            }
            let word = self.name()?;
            let (name, index) = split_number(&word);
            semantic = Some(Semantic {
                name: Rc::from(name.to_ascii_uppercase()),
                index,
            });
        }
        let body = match self.take(";") {
            true => None,
            false => {
                self.expect("{")?;
                Some(self.statements()?)
            }
        };
        self.scopes.pop();
        Ok(FunctionSyntax {
            place,
            qualifiers,
            attributes,
            result,
            semantic,
            name,
            parameters,
            body,
        })
    }

    fn block(&mut self, place: Place, qualifiers: Rc<Qualifiers>) -> Result<BlockSyntax> {
        let name = match self.name_at(0) {
            Some(_) => self.name()?,
            None => {
                self.unnamed += 1;
                Rc::from(alloc::format!("block#{}", self.unnamed))
            }
        };
        let mut register = None;
        while self.take(":") {
            match self.take_word("register") {
                true => register = Some(self.register()?),
                false => {
                    self.name()?;
                }
            }
        }
        self.expect("{")?;
        let mut members = Vec::new();
        while !self.take("}") {
            if self.take(";") {
                continue;
            }
            let start = self.place();
            let qualifiers = Rc::new(self.qualifiers()?);
            let of = self.type_syntax()?;
            let is_visible = self.dialect == Dialect::Hlsl;
            members.push(self.declarators(start, qualifiers, of, is_visible)?);
        }
        let mut instance = None;
        if self.dialect == Dialect::Glsl {
            if self.name_at(0).is_some() {
                instance = Some(self.declarator(true)?);
            } else {
                for name in members.iter().flat_map(|member| &member.names) {
                    let name = name.name.clone();
                    self.know(&name, false);
                }
            }
            self.expect(";")?;
        } else {
            self.take(";");
        }
        Ok(BlockSyntax {
            place,
            qualifiers,
            name,
            members,
            instance,
            register,
        })
    }

    fn alias(&mut self) -> Result<(TypeSyntax, Declarator)> {
        self.at += 1;
        self.qualifiers()?;
        let of = self.type_syntax()?;
        let place = self.place();
        let name = self.name()?;
        let name = self.global_name(name);
        let dimensions = self.dimensions()?;
        self.expect(";")?;
        self.know(&name, true);
        let declarator = Declarator {
            place,
            name,
            dimensions,
            semantic: None,
            register: None,
            offset: None,
            value: None,
        };
        Ok((of, declarator))
    }

    fn item(&mut self) -> Result<()> {
        let place = self.place();
        if self.take(";") {
            return Ok(());
        }
        for (mark, by_rows) in [("#row_major", true), ("#column_major", false)] {
            if self.take(mark) {
                self.items.push(Item::MatrixOrder { by_rows });
                return Ok(());
            }
        }
        match (self.dialect, self.name_at(0).map(|name| &**name)) {
            (Dialect::Glsl, Some("precision")) => {
                self.at += 3;
                return self.expect(";");
            }
            (Dialect::Hlsl, Some("typedef")) => {
                let (of, name) = self.alias()?;
                self.items.push(Item::Alias(of, name));
                return Ok(());
            }
            (Dialect::Hlsl, Some("namespace")) => return self.deeper(Self::namespace),
            (Dialect::Hlsl, Some("cbuffer" | "tbuffer")) => {
                let word = self.name()?;
                let qualifiers = Rc::new(Qualifiers {
                    words: alloc::vec![word],
                    ..Qualifiers::default()
                });
                let block = self.block(place, qualifiers)?;
                self.items.push(Item::Block(Rc::new(block)));
                return Ok(());
            }
            (
                Dialect::Hlsl,
                Some("technique" | "technique10" | "technique11" | "Technique" | "TECHNIQUE"),
            ) => {
                while !self.take("{") {
                    if self.at >= self.tokens.len() {
                        return self.wrong("'{'");
                    }
                    self.at += 1;
                }
                return self.skip_to("{", "}");
            }
            _ => {}
        }
        let attributes = self.attributes()?;
        let qualifiers = Rc::new(self.qualifiers()?);
        let has_qualifiers = !qualifiers.words.is_empty() || !qualifiers.layout.is_empty();
        if self.dialect == Dialect::Glsl && has_qualifiers {
            if self.take(";") {
                let item = Item::Qualify(place, qualifiers, Vec::new());
                self.items.push(item);
                return Ok(());
            }
            if self.name_at(0).is_some() && self.is_at(1, "{") && !self.is_word("struct") {
                let block = self.block(place, qualifiers)?;
                self.items.push(Item::Block(Rc::new(block)));
                return Ok(());
            }
            if self.name_at(0).is_some() && (self.is_at(1, ";") || self.is_at(1, ",")) {
                let mut names = alloc::vec![self.name()?];
                while self.take(",") {
                    names.push(self.name()?);
                }
                self.expect(";")?;
                let item = Item::Qualify(place, qualifiers, names);
                self.items.push(item);
                return Ok(());
            }
        }
        let of = self.type_syntax()?;
        if self.name_at(0).is_some() && self.is_at(1, "(") {
            let function = self.function(place, qualifiers, attributes, of, true)?;
            self.items.push(Item::Function(Rc::new(function)));
            return Ok(());
        }
        let declaration = self.declarators(place, qualifiers, of, true)?;
        self.items.push(Item::Declare(declaration));
        Ok(())
    }

    fn namespace(&mut self) -> Result<()> {
        self.at += 1;
        let name = self.name()?;
        self.expect("{")?;
        let outer = self.prefix.len();
        self.prefix.push_str(&name);
        self.prefix.push_str("::");
        while !self.take("}") {
            if self.at >= self.tokens.len() {
                return self.wrong("'}'");
            }
            self.item()?;
        }
        self.prefix.truncate(outer);
        Ok(())
    }

    /// The statements up to the closing brace, in a scope of their own.
    fn statements(&mut self) -> Result<Vec<Statement>> {
        self.scopes.push(BTreeMap::new());
        let mut statements = Vec::new();
        while !self.take("}") {
            if self.at >= self.tokens.len() {
                return self.wrong("'}'");
            }
            if self.take(";") {
                continue;
            }
            statements.push(self.deeper(Self::statement)?);
        }
        self.scopes.pop();
        Ok(statements)
    }

    /// Whether a declaration starts here and not an expression.
    fn is_declaration(&self) -> bool {
        if self.is_qualifier() || self.is_word("struct") {
            return true;
        }
        let Some((name, mut at)) = self.path_at(0) else {
            return false;
        };
        if !self.is_type_name(&name) {
            return false;
        }
        if self.dialect == Dialect::Hlsl && self.is_at(at, "<") {
            return true;
        }
        while self.is_at(at, "[") {
            let mut depth = 0u32;
            loop {
                depth += u32::from(self.is_at(at, "["));
                depth -= u32::from(self.is_at(at, "]"));
                at += 1;
                if depth == 0 {
                    break;
                }
                if self.at + at >= self.tokens.len() {
                    return false;
                }
            }
        }
        self.name_at(at).is_some()
    }

    fn declaration(&mut self) -> Result<Declaration> {
        let place = self.place();
        let qualifiers = Rc::new(self.qualifiers()?);
        let of = self.type_syntax()?;
        self.declarators(place, qualifiers, of, true)
    }

    fn body(&mut self) -> Result<Box<Statement>> {
        self.scopes.push(BTreeMap::new());
        let statement = self.deeper(Self::statement)?;
        self.scopes.pop();
        Ok(Box::new(statement))
    }

    fn condition(&mut self) -> Result<Statement> {
        let place = self.place();
        if !self.is_declaration() {
            let condition = self.expression(SEQUENCE)?;
            return Ok(Statement {
                place,
                kind: StatementKind::Express(condition),
            });
        }
        let qualifiers = Rc::new(self.qualifiers()?);
        let of = self.type_syntax()?;
        let names = alloc::vec![self.declarator(true)?];
        Ok(Statement {
            place,
            kind: StatementKind::Declare(Declaration {
                place,
                qualifiers,
                of,
                names,
            }),
        })
    }

    fn statement(&mut self) -> Result<Statement> {
        let place = self.place();
        self.attributes()?;
        let kind = self.statement_kind()?;
        Ok(Statement { place, kind })
    }

    fn statement_kind(&mut self) -> Result<StatementKind> {
        if self.take("{") {
            return Ok(StatementKind::Block(self.statements()?));
        }
        if self.take(";") {
            return Ok(StatementKind::Block(Vec::new()));
        }
        let word = self.name_at(0).cloned();
        let has_bracket = self.is_at(1, "(");
        let has_end = self.is_at(1, ";");
        match word.as_deref() {
            Some("if") if has_bracket => {
                self.at += 2;
                let condition = self.expression(SEQUENCE)?;
                self.expect(")")?;
                let yes = self.body()?;
                let no = match self.take_word("else") {
                    true => Some(self.body()?),
                    false => None,
                };
                Ok(StatementKind::If(condition, yes, no))
            }
            Some("while") if has_bracket => {
                self.at += 2;
                self.scopes.push(BTreeMap::new());
                let condition = Some(self.condition()?);
                self.expect(")")?;
                let body = *self.body()?;
                self.scopes.pop();
                Ok(StatementKind::For(Box::new(Loop {
                    first: None,
                    condition,
                    after: None,
                    body,
                })))
            }
            Some("for") if has_bracket => {
                self.at += 2;
                let is_scoped = self.dialect == Dialect::Glsl;
                if is_scoped {
                    self.scopes.push(BTreeMap::new());
                }
                let first = match self.take(";") {
                    true => None,
                    false => Some(self.deeper(Self::statement)?),
                };
                let condition = match self.is(";") {
                    true => None,
                    false => Some(self.condition()?),
                };
                self.expect(";")?;
                let after = match self.is(")") {
                    true => None,
                    false => Some(self.expression(SEQUENCE)?),
                };
                self.expect(")")?;
                let body = *self.body()?;
                if is_scoped {
                    self.scopes.pop();
                }
                Ok(StatementKind::For(Box::new(Loop {
                    first,
                    condition,
                    after,
                    body,
                })))
            }
            Some("do") => {
                self.at += 1;
                let body = self.body()?;
                if !self.take_word("while") {
                    return self.wrong("'while'");
                }
                self.expect("(")?;
                let condition = self.expression(SEQUENCE)?;
                self.expect(")")?;
                self.expect(";")?;
                Ok(StatementKind::DoWhile(body, condition))
            }
            Some("switch") if has_bracket => {
                self.at += 2;
                let value = self.expression(SEQUENCE)?;
                self.expect(")")?;
                self.expect("{")?;
                Ok(StatementKind::Switch(value, self.statements()?))
            }
            Some("case") => {
                self.at += 1;
                let value = self.expression(CHOICE)?;
                self.expect(":")?;
                Ok(StatementKind::Case(Some(value)))
            }
            Some("default") => {
                self.at += 1;
                self.expect(":")?;
                Ok(StatementKind::Case(None))
            }
            Some("return") => {
                self.at += 1;
                let value = match self.is(";") {
                    true => None,
                    false => Some(self.initial()?),
                };
                self.expect(";")?;
                Ok(StatementKind::Return(value))
            }
            Some("break") if has_end => {
                self.at += 2;
                Ok(StatementKind::Break)
            }
            Some("continue") if has_end => {
                self.at += 2;
                Ok(StatementKind::Continue)
            }
            Some("discard") if has_end => {
                self.at += 2;
                Ok(StatementKind::Discard)
            }
            Some("typedef") if self.dialect == Dialect::Hlsl => {
                let (of, name) = self.alias()?;
                Ok(StatementKind::Alias(of, name))
            }
            Some("precision") if self.dialect == Dialect::Glsl => {
                self.at += 3;
                self.expect(";")?;
                Ok(StatementKind::Block(Vec::new()))
            }
            _ if self.is_declaration() => Ok(StatementKind::Declare(self.declaration()?)),
            _ => {
                let expression = self.expression(SEQUENCE)?;
                self.expect(";")?;
                Ok(StatementKind::Express(expression))
            }
        }
    }

    /// An expression whose operations bind at least as strongly as `least`.
    fn expression(&mut self, least: u8) -> Result<Expression> {
        self.deeper(|parser| parser.operations(least))
    }

    fn operations(&mut self, least: u8) -> Result<Expression> {
        let mut left = self.unary()?;
        loop {
            let place = self.place();
            let Some(&Token {
                kind: Kind::Mark(mark),
                ..
            }) = self.tokens.get(self.at)
            else {
                return Ok(left);
            };
            let kind = if let Some(own) = strength(mark) {
                if own < least {
                    return Ok(left);
                }
                self.at += 1;
                let right = self.expression(own + 1)?;
                ExpressionKind::Binary(mark, Box::new(left), Box::new(right))
            } else if mark == "?" && least <= CHOICE {
                self.at += 1;
                let yes = self.expression(ASSIGNMENT)?;
                self.expect(":")?;
                let no = self.expression(ASSIGNMENT)?;
                ExpressionKind::Choose(Box::new([left, yes, no]))
            } else if mark == "," && least == SEQUENCE {
                let mut parts = alloc::vec![left];
                while self.take(",") {
                    parts.push(self.expression(ASSIGNMENT)?);
                }
                ExpressionKind::Sequence(parts)
            } else if let Some(operation) = assigned(mark).filter(|_| least <= ASSIGNMENT) {
                self.at += 1;
                let right = self.initial()?;
                ExpressionKind::Assign(operation, Box::new(left), Box::new(right))
            } else {
                return Ok(left);
            };
            left = Expression { place, kind };
        }
    }

    /// The type in brackets here when a cast starts, HLSL's way.
    fn cast(&mut self) -> Result<Option<TypeSyntax>> {
        if self.dialect != Dialect::Hlsl || !self.is("(") {
            return Ok(None);
        }
        let mut at = 1;
        while matches!(
            self.name_at(at).map(|name| &**name),
            Some("const" | "struct")
        ) {
            at += 1;
        }
        let Some((name, end)) = self.path_at(at) else {
            return Ok(None);
        };
        let is_cast = self.is_type_name(&name)
            && (self.is_at(end, ")")
                || self.is_at(end, "[")
                || self.is_at(end, "<")
                || &*name == "unsigned");
        if !is_cast {
            return Ok(None);
        }
        self.at += 1;
        self.qualifiers()?;
        let mut of = self.type_syntax()?;
        of.dimensions = self.dimensions()?;
        self.expect(")")?;
        Ok(Some(of))
    }

    fn unary(&mut self) -> Result<Expression> {
        let place = self.place();
        for mark in ["-", "+", "!", "~", "++", "--"] {
            if self.take(mark) {
                let operand = self.deeper(Self::unary)?;
                return Ok(Expression {
                    place,
                    kind: ExpressionKind::Unary(mark, Box::new(operand)),
                });
            }
        }
        if let Some(of) = self.cast()? {
            let operand = self.deeper(Self::unary)?;
            return Ok(Expression {
                place,
                kind: ExpressionKind::Cast(Box::new(of), Box::new(operand)),
            });
        }
        let mut whole = self.primary()?;
        loop {
            let place = self.place();
            let kind = if self.take(".") {
                let name = self.name()?;
                match self.take("(") {
                    true => ExpressionKind::Method(Box::new(whole), name, self.arguments()?),
                    false => ExpressionKind::Member(Box::new(whole), name),
                }
            } else if self.take("[") {
                let index = self.expression(SEQUENCE)?;
                self.expect("]")?;
                ExpressionKind::Index(Box::new(whole), Box::new(index))
            } else if self.take("++") {
                ExpressionKind::After("++", Box::new(whole))
            } else if self.take("--") {
                ExpressionKind::After("--", Box::new(whole))
            } else {
                return Ok(whole);
            };
            whole = Expression { place, kind };
        }
    }

    /// The arguments up to the closing bracket; the opening one is taken already.
    fn arguments(&mut self) -> Result<Vec<Expression>> {
        let mut arguments = Vec::new();
        if self.is_word("void") && self.is_at(1, ")") {
            self.at += 1;
        }
        while !self.take(")") {
            arguments.push(self.initial()?);
            if !self.take(",") && !self.is(")") {
                return self.wrong("','");
            }
        }
        Ok(arguments)
    }

    fn primary(&mut self) -> Result<Expression> {
        let place = self.place();
        let Some(token) = self.tokens.get(self.at).cloned() else {
            return self.wrong("an expression");
        };
        let kind = match token.kind {
            Kind::Number(text) => {
                self.at += 1;
                match number(&text) {
                    Some(Number::Integer { bits, of }) => ExpressionKind::Integer { bits, of },
                    Some(Number::Float { value, of }) => ExpressionKind::Float { value, of },
                    None => return fault(place, alloc::format!("'{text}' is no number")),
                }
            }
            Kind::Text(mut text) => {
                self.at += 1;
                while let Some(Token {
                    kind: Kind::Text(more),
                    ..
                }) = self.tokens.get(self.at)
                {
                    text = Rc::from(alloc::format!("{text}{more}"));
                    self.at += 1;
                }
                ExpressionKind::Text(text)
            }
            Kind::Mark("(") => {
                self.at += 1;
                let inner = self.expression(SEQUENCE)?;
                self.expect(")")?;
                return Ok(inner);
            }
            Kind::Mark("{") => return self.initial(),
            Kind::Name(name) if matches!(&*name, "true" | "false" | "TRUE" | "FALSE") => {
                self.at += 1;
                ExpressionKind::Truth(name.eq_ignore_ascii_case("true"))
            }
            Kind::Name(_) | Kind::Mark("::") => {
                let Some((name, end)) = self.path_at(0) else {
                    return self.wrong("a name");
                };
                if self.is_type() {
                    let of = self.type_syntax()?;
                    self.expect("(")?;
                    ExpressionKind::Construct(Box::new(of), self.arguments()?)
                } else {
                    self.at += end;
                    match self.take("(") {
                        true => ExpressionKind::Call(name, self.arguments()?),
                        false => ExpressionKind::Name(name),
                    }
                }
            }
            _ => return self.wrong("an expression"),
        };
        Ok(Expression { place, kind })
    }
}
