//! The preprocessor: macros, conditions and included files.

use super::token::{Kind, Number, Token, number, tokens};
use super::{Dialect, Place, Result, fault};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const MOST_FILES: usize = 1 << 12;
const MOST_INCLUDES: usize = 64;
const MOST_TOKENS: usize = 1 << 22;
const MOST_DEPTH: u32 = 200;

/// A file an `#include` asks for.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub name: &'a str,
    /// Written between angle brackets.
    pub is_system: bool,
    /// The file that asks.
    pub parent: &'a str,
}

/// A file found for an `#include`: its name and what is in it.
pub type Included = (String, Vec<u8>);

/// Finds the files a source includes.
pub type Finder<'a> = dyn FnMut(&Request<'_>) -> Option<Included> + 'a;

#[derive(Debug, Clone)]
struct Macro {
    parameters: Option<Vec<Rc<str>>>,
    is_variadic: bool,
    body: Vec<Token>,
}

#[derive(Debug, Clone, Copy)]
struct Condition {
    is_live: bool,
    /// One of its branches was taken already, or nothing around it is live.
    is_done: bool,
    has_else: bool,
}

/// A preprocessor and what it has read so far.
pub struct Preprocessor<'a> {
    dialect: Dialect,
    finder: Option<&'a mut Finder<'a>>,
    macros: BTreeMap<Rc<str>, Rc<Macro>>,
    conditions: Vec<Condition>,
    open: usize,
    written: usize,
    /// The tokens left for the parser.
    pub output: Vec<Token>,
    /// The names of the files, by number.
    pub files: Vec<String>,
    /// What `#version` says: the number, and the profile when it names one.
    pub version: Option<(u32, Option<Rc<str>>)>,
    /// Each `#extension` with what it asks for.
    pub extensions: Vec<(Rc<str>, Rc<str>)>,
}

impl core::fmt::Debug for Preprocessor<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Preprocessor")
            .field("dialect", &self.dialect)
            .field("files", &self.files)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

fn is_word(token: Option<&Token>, word: &str) -> bool {
    token
        .and_then(Token::name)
        .is_some_and(|name| &**name == word)
}

/// `tokens` as one text, with a space where there was any.
fn spelled(tokens: &[Token]) -> String {
    let mut text = String::new();
    for (index, token) in tokens.iter().enumerate() {
        if index > 0 && token.is_spaced {
            text.push(' ');
        }
        text.push_str(&token.spelled());
    }
    text
}

impl<'a> Preprocessor<'a> {
    /// One that knows no macros yet.
    pub fn new(dialect: Dialect, finder: Option<&'a mut Finder<'a>>) -> Self {
        Self {
            dialect,
            finder,
            macros: BTreeMap::new(),
            conditions: Vec::new(),
            open: 0,
            written: 0,
            output: Vec::new(),
            files: Vec::new(),
            version: None,
            extensions: Vec::new(),
        }
    }

    /// Makes `name` stand for what `body` says.
    pub fn define(&mut self, name: &str, body: &str) {
        let given = Macro {
            parameters: None,
            is_variadic: false,
            body: tokens(body, 0, 0),
        };
        self.macros.insert(Rc::from(name), Rc::new(given));
    }

    /// Reads a whole file.
    ///
    /// # Errors
    /// When a directive is wrong or an included file isn't found.
    pub fn read(&mut self, name: &str, source: &str) -> Result<()> {
        let file = u16::try_from(self.files.len()).unwrap_or(u16::MAX);
        let start = Place { file, line: 1 };
        if self.files.len() >= MOST_FILES || self.open >= MOST_INCLUDES {
            return fault(start, "too many files are included");
        }
        self.files.push(name.to_string());
        self.open += 1;
        let depth = self.conditions.len();
        let mut all = tokens(source, file, 1);
        let mut at = 0;
        let mut run = Vec::new();
        while at < all.len() {
            if !(all[at].is_first && all[at].is("#")) {
                if self.is_live() {
                    run.push(all[at].clone());
                }
                at += 1;
                continue;
            }
            self.flush(&mut run)?;
            let end = all[at + 1..]
                .iter()
                .position(|token| token.is_first)
                .map_or(all.len(), |further| at + 1 + further);
            let place = all[at].place;
            let line = all[at + 1..end].to_vec();
            if let Some((line, file)) = self.directive(&line, place)? {
                for token in &mut all[end..] {
                    let further = token.place.line.saturating_sub(place.line + 1);
                    token.place = Place {
                        file: file.unwrap_or(token.place.file),
                        line: line.saturating_add(further),
                    };
                }
            }
            at = end;
        }
        self.flush(&mut run)?;
        self.open -= 1;
        match self.conditions.len() == depth {
            true => Ok(()),
            false => fault(start, "an #if has no #endif"),
        }
    }

    fn is_live(&self) -> bool {
        self.conditions
            .last()
            .is_none_or(|condition| condition.is_live)
    }

    fn flush(&mut self, run: &mut Vec<Token>) -> Result<()> {
        if !run.is_empty() {
            let expanded = self.expand(core::mem::take(run), 0)?;
            self.output.extend(expanded);
        }
        Ok(())
    }

    /// Follows a directive; the line and file the next line has from here on when it says so.
    fn directive(&mut self, line: &[Token], place: Place) -> Result<Option<(u32, Option<u16>)>> {
        let Some((first, rest)) = line.split_first() else {
            return Ok(None);
        };
        let Some(word) = first.name() else {
            return match self.is_live() {
                true => fault(place, "a directive has no name"),
                false => Ok(None),
            };
        };
        match &**word {
            "if" | "ifdef" | "ifndef" => {
                let is_outer_live = self.is_live();
                let is_live = is_outer_live && self.holds(word, rest, place)?;
                self.conditions.push(Condition {
                    is_live,
                    is_done: is_live || !is_outer_live,
                    has_else: false,
                });
                return Ok(None);
            }
            "elif" => {
                let Some(&Condition {
                    is_done,
                    has_else: false,
                    ..
                }) = self.conditions.last()
                else {
                    return fault(place, "#elif has no #if");
                };
                let is_live = !is_done && self.holds("if", rest, place)?;
                if let Some(condition) = self.conditions.last_mut() {
                    condition.is_live = is_live;
                    condition.is_done |= is_live;
                }
                return Ok(None);
            }
            "else" => {
                return match self.conditions.last_mut() {
                    Some(condition) if !condition.has_else => {
                        condition.is_live = !condition.is_done;
                        condition.is_done = true;
                        condition.has_else = true;
                        Ok(None)
                    }
                    _ => fault(place, "#else has no #if"),
                };
            }
            "endif" => {
                return match self.conditions.pop() {
                    Some(_) => Ok(None),
                    None => fault(place, "#endif has no #if"),
                };
            }
            _ if !self.is_live() => return Ok(None),
            "define" => self.define_macro(rest, place)?,
            "undef" => match rest.first().and_then(Token::name) {
                Some(name) => {
                    self.macros.remove(name);
                }
                None => return fault(place, "#undef needs a name"),
            },
            "error" => return fault(place, alloc::format!("#error {}", spelled(rest))),
            "version" => self.version(rest, place)?,
            "extension" => match (rest.first(), rest.get(2)) {
                (Some(name), Some(behaviour)) if rest[1].is(":") => {
                    let both = [name, behaviour].map(|token| Rc::from(token.spelled()));
                    let [name, behaviour] = both;
                    self.extensions.push((name, behaviour));
                }
                _ => return fault(place, "#extension needs a name and what to do"),
            },
            "include" => self.include(rest, place)?,
            "line" => return self.line(rest, place),
            "pragma" => self.pragma(rest),
            "warning" | "ident" => {}
            other => return fault(place, alloc::format!("#{other} is no directive")),
        }
        Ok(None)
    }

    fn define_macro(&mut self, rest: &[Token], place: Place) -> Result<()> {
        let Some(name) = rest.first().and_then(Token::name) else {
            return fault(place, "#define needs a name");
        };
        let mut body = &rest[1..];
        let mut parameters = None;
        let mut is_variadic = false;
        if body
            .first()
            .is_some_and(|token| token.is("(") && !token.is_spaced)
        {
            let end = body.iter().position(|token| token.is(")"));
            let Some(end) = end else {
                return fault(place, "#define's parameters have no end");
            };
            let mut names = Vec::new();
            for token in &body[1..end] {
                match &token.kind {
                    Kind::Name(name) => names.push(name.clone()),
                    Kind::Mark("...") => {
                        is_variadic = true;
                        names.push(Rc::from("__VA_ARGS__"));
                    }
                    Kind::Mark(",") => {}
                    _ => return fault(place, "#define's parameters are no names"),
                }
            }
            parameters = Some(names);
            body = &body[end + 1..];
        }
        let given = Macro {
            parameters,
            is_variadic,
            body: body.to_vec(),
        };
        self.macros.insert(name.clone(), Rc::new(given));
        Ok(())
    }

    fn version(&mut self, rest: &[Token], place: Place) -> Result<()> {
        let said = match rest.first().map(|token| &token.kind) {
            Some(Kind::Number(text)) => text.parse().ok(),
            _ => None,
        };
        let Some(number) = said else {
            return fault(place, "#version needs a number");
        };
        let profile = rest.get(1).and_then(Token::name).cloned();
        self.define("__VERSION__", &alloc::format!("{number}"));
        let is_embedded = number == 100 || profile.as_deref() == Some("es");
        match (is_embedded, profile.as_deref()) {
            (true, _) => self.define("GL_ES", "1"),
            (false, Some("compatibility")) => self.define("GL_compatibility_profile", "1"),
            (false, _) if number >= 150 => self.define("GL_core_profile", "1"),
            _ => {}
        }
        self.version = Some((number, profile));
        Ok(())
    }

    fn include(&mut self, rest: &[Token], place: Place) -> Result<()> {
        let line = match rest.first().map(|token| &token.kind) {
            Some(Kind::Name(_)) => self.expand(rest.to_vec(), 0)?,
            _ => rest.to_vec(),
        };
        let (name, is_system) = match line.first().map(|token| &token.kind) {
            Some(Kind::Text(text)) => (text.to_string(), false),
            Some(Kind::Mark("<")) => {
                let whole = spelled(&line[1..]);
                let end = whole.find('>').unwrap_or(whole.len());
                (whole[..end].to_string(), true)
            }
            _ => return fault(place, "#include needs a file's name"),
        };
        let parent = self
            .files
            .get(usize::from(place.file))
            .cloned()
            .unwrap_or_default();
        let request = Request {
            name: &name,
            is_system,
            parent: &parent,
        };
        let found = self.finder.as_mut().and_then(|finder| finder(&request));
        let Some((name, bytes)) = found else {
            return fault(place, alloc::format!("the file \"{name}\" isn't found"));
        };
        self.read(&name, &String::from_utf8_lossy(&bytes))
    }

    fn line(&mut self, rest: &[Token], place: Place) -> Result<Option<(u32, Option<u16>)>> {
        let line = self.expand(rest.to_vec(), 0)?;
        let number = |token: Option<&Token>| match token.map(|token| &token.kind) {
            Some(Kind::Number(text)) => text.parse::<u32>().ok(),
            _ => None,
        };
        let Some(next) = number(line.first()) else {
            return fault(place, "#line needs a number");
        };
        let file = match line.get(1).map(|token| &token.kind) {
            Some(Kind::Text(name)) if self.files.len() < MOST_FILES => {
                let known = self.files.iter().position(|file| **file == **name);
                let index = known.unwrap_or_else(|| {
                    self.files.push(name.to_string());
                    self.files.len() - 1
                });
                u16::try_from(index).ok()
            }
            Some(Kind::Number(_)) => number(line.get(1)).and_then(|file| u16::try_from(file).ok()),
            _ => None,
        };
        Ok(Some((next, file)))
    }

    /// Leaves a mark in the output where a pragma changes how matrices are stored.
    fn pragma(&mut self, rest: &[Token]) {
        let is_packing = is_word(rest.first(), "pack_matrix");
        let Some(order) = rest.get(2).and_then(Token::name).filter(|_| is_packing) else {
            return;
        };
        let mark = match &**order {
            "row_major" => "#row_major",
            "column_major" => "#column_major",
            _ => return,
        };
        self.output.push(Token {
            kind: Kind::Mark(mark),
            ..rest[0].clone()
        });
    }

    fn holds(&mut self, word: &str, rest: &[Token], place: Place) -> Result<bool> {
        if word != "if" {
            return match rest.first().and_then(Token::name) {
                Some(name) => Ok(self.is_defined(name) == (word == "ifdef")),
                None => fault(place, alloc::format!("#{word} needs a name")),
            };
        }
        let mut line = Vec::with_capacity(rest.len());
        let mut at = 0;
        while at < rest.len() {
            if !is_word(rest.get(at), "defined") {
                line.push(rest[at].clone());
                at += 1;
                continue;
            }
            let has_bracket = rest.get(at + 1).is_some_and(|token| token.is("("));
            let named = at + 1 + usize::from(has_bracket);
            let Some(name) = rest.get(named).and_then(Token::name) else {
                return fault(place, "defined needs a name");
            };
            let is_defined = self.is_defined(name);
            line.push(Token {
                kind: Kind::Number(Rc::from(if is_defined { "1" } else { "0" })),
                ..rest[at].clone()
            });
            at = named + 1 + usize::from(has_bracket);
        }
        let line = self.expand(line, 0)?;
        let mut condition = Calculation {
            tokens: &line,
            at: 0,
            place,
        };
        let value = condition.binary(0, 0)?;
        match condition.at == line.len() {
            true => Ok(value != 0),
            false => fault(place, "a condition has more after its end"),
        }
    }

    fn is_defined(&self, name: &str) -> bool {
        self.macros.contains_key(name)
            || matches!(name, "__LINE__" | "__FILE__")
            || self.dialect == Dialect::Glsl && name == "__VERSION__"
    }

    fn expand(&mut self, given: Vec<Token>, depth: u32) -> Result<Vec<Token>> {
        let mut input = given;
        input.reverse();
        let mut output = Vec::with_capacity(input.len());
        while let Some(token) = input.pop() {
            let place = token.place;
            self.written += 1;
            if self.written > MOST_TOKENS || depth > MOST_DEPTH {
                return fault(place, "macros make too much of the source");
            }
            let Kind::Name(name) = &token.kind else {
                output.push(token);
                continue;
            };
            let standing = match &**name {
                "__LINE__" => Some(Kind::Number(Rc::from(alloc::format!("{}", place.line)))),
                "__FILE__" => Some(self.file_name(place)),
                _ => None,
            };
            if let Some(kind) = standing {
                output.push(Token { kind, ..token });
                continue;
            }
            let found = match self.macros.get(name) {
                Some(found) if !token.hidden.contains(name) => found.clone(),
                _ => {
                    output.push(token);
                    continue;
                }
            };
            let arguments = match &found.parameters {
                None => Vec::new(),
                Some(_) if !input.last().is_some_and(|next| next.is("(")) => {
                    output.push(token);
                    continue;
                }
                Some(parameters) => {
                    input.pop();
                    let last = match found.is_variadic {
                        true => parameters.len(),
                        false => usize::MAX,
                    };
                    let mut arguments = take_arguments(&mut input, place, last)?;
                    if parameters.is_empty() && arguments.len() == 1 && arguments[0].is_empty() {
                        arguments.clear();
                    }
                    if found.is_variadic && arguments.len() + 1 == parameters.len() {
                        arguments.push(Vec::new());
                    }
                    if arguments.len() != parameters.len() {
                        let text = alloc::format!("{name} takes {} arguments", parameters.len());
                        return fault(place, text);
                    }
                    arguments
                }
            };
            let replaced = self.replaced(&found, name, &arguments, &token, depth)?;
            input.extend(replaced.into_iter().rev());
        }
        Ok(output)
    }

    fn file_name(&self, place: Place) -> Kind {
        match (self.dialect, self.files.get(usize::from(place.file))) {
            (Dialect::Hlsl, Some(name)) => Kind::Text(Rc::from(&**name)),
            _ => Kind::Number(Rc::from(alloc::format!("{}", place.file))),
        }
    }

    /// The body of a macro with its arguments in it.
    fn replaced(
        &mut self,
        found: &Macro,
        name: &Rc<str>,
        arguments: &[Vec<Token>],
        used: &Token,
        depth: u32,
    ) -> Result<Vec<Token>> {
        const NOTHING: Kind = Kind::Mark("");
        let argument_of = |token: &Token| -> Option<&Vec<Token>> {
            let parameters = found.parameters.as_ref()?;
            let name = token.name()?;
            let index = parameters.iter().position(|parameter| parameter == name)?;
            arguments.get(index)
        };
        let nothing = Token {
            kind: NOTHING,
            ..used.clone()
        };
        let mut result: Vec<Token> = Vec::new();
        let mut at = 0;
        while let Some(token) = found.body.get(at) {
            let next = found.body.get(at + 1);
            if token.is("##")
                && let (Some(next), Some(left)) = (next, result.pop())
            {
                let right = match argument_of(next) {
                    Some(argument) => argument.clone(),
                    None => alloc::vec![next.clone()],
                };
                let mut right = right.into_iter();
                let first = right.next().unwrap_or_else(|| nothing.clone());
                let text = left.spelled() + &first.spelled();
                let mut joined = tokens(&text, 0, 0);
                if let Some(first) = joined.first_mut() {
                    first.is_spaced = left.is_spaced;
                }
                if joined.is_empty() {
                    joined.push(nothing.clone());
                }
                result.extend(joined);
                result.extend(right);
                at += 2;
                continue;
            }
            if token.is("#")
                && let Some(argument) = next.and_then(argument_of)
            {
                result.push(Token {
                    kind: Kind::Text(Rc::from(spelled(argument))),
                    ..token.clone()
                });
                at += 2;
                continue;
            }
            match argument_of(token) {
                Some(argument) => {
                    let is_joined = next.is_some_and(|next| next.is("##"));
                    let mut own = match is_joined {
                        true => argument.clone(),
                        false => self.expand(argument.clone(), depth + 1)?,
                    };
                    if own.is_empty() {
                        own.push(nothing.clone());
                    }
                    own[0].is_spaced = token.is_spaced;
                    result.extend(own);
                }
                None => result.push(token.clone()),
            }
            at += 1;
        }
        result.retain(|token| token.kind != NOTHING);
        let hidden = used.hidden.with(name);
        for (index, token) in result.iter_mut().enumerate() {
            token.place = used.place;
            token.is_first = false;
            token.hidden = match token.hidden.is_empty() {
                true => hidden.clone(),
                false => token.hidden.with(name),
            };
            if index == 0 {
                token.is_spaced = used.is_spaced;
            }
        }
        Ok(result)
    }
}

/// The arguments up to the closing bracket; from number `last` on, commas belong to the last.
fn take_arguments(input: &mut Vec<Token>, place: Place, last: usize) -> Result<Vec<Vec<Token>>> {
    let mut arguments = alloc::vec![Vec::new()];
    let mut depth = 0u32;
    while let Some(token) = input.pop() {
        match token.kind {
            Kind::Mark("(") => depth += 1,
            Kind::Mark(")") if depth == 0 => return Ok(arguments),
            Kind::Mark(")") => depth -= 1,
            Kind::Mark(",") if depth == 0 && arguments.len() < last => {
                arguments.push(Vec::new());
                continue;
            }
            _ => {}
        }
        if let Some(argument) = arguments.last_mut() {
            argument.push(token);
        }
    }
    fault(place, "a macro's arguments have no end")
}

/// The calculation of a condition.
struct Calculation<'a> {
    tokens: &'a [Token],
    at: usize,
    place: Place,
}

fn strength(mark: &str) -> Option<u8> {
    Some(match mark {
        "||" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | ">" | "<=" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        _ => return None,
    })
}

impl Calculation<'_> {
    fn mark(&self) -> Option<&'static str> {
        match self.tokens.get(self.at)?.kind {
            Kind::Mark(mark) => Some(mark),
            _ => None,
        }
    }

    fn binary(&mut self, least: u8, depth: u32) -> Result<i64> {
        if depth > MOST_DEPTH {
            return fault(self.place, "a condition is too deep");
        }
        let mut left = self.unary(depth + 1)?;
        while let Some(mark) = self.mark() {
            let Some(strength) = strength(mark).filter(|&strength| strength > least) else {
                break;
            };
            self.at += 1;
            let right = self.binary(strength, depth + 1)?;
            left = match mark {
                "||" => i64::from(left != 0 || right != 0),
                "&&" => i64::from(left != 0 && right != 0),
                "|" => left | right,
                "^" => left ^ right,
                "&" => left & right,
                "==" => i64::from(left == right),
                "!=" => i64::from(left != right),
                "<" => i64::from(left < right),
                ">" => i64::from(left > right),
                "<=" => i64::from(left <= right),
                ">=" => i64::from(left >= right),
                "<<" => left.wrapping_shl(right as u32),
                ">>" => left.wrapping_shr(right as u32),
                "+" => left.wrapping_add(right),
                "-" => left.wrapping_sub(right),
                "*" => left.wrapping_mul(right),
                _ if right == 0 => return fault(self.place, "a condition divides by zero"),
                "/" => left.wrapping_div(right),
                _ => left.wrapping_rem(right),
            };
        }
        if least == 0 && self.mark() == Some("?") {
            self.at += 1;
            let yes = self.binary(0, depth + 1)?;
            if self.mark() != Some(":") {
                return fault(self.place, "a choice has no other side");
            }
            self.at += 1;
            let no = self.binary(0, depth + 1)?;
            left = if left != 0 { yes } else { no };
        }
        Ok(left)
    }

    fn unary(&mut self, depth: u32) -> Result<i64> {
        let Some(token) = self.tokens.get(self.at) else {
            return fault(self.place, "a condition ends too early");
        };
        self.at += 1;
        if depth > MOST_DEPTH {
            return fault(self.place, "a condition is too deep");
        }
        Ok(match &token.kind {
            Kind::Number(text) => match number(text) {
                Some(Number::Integer { bits, .. }) => bits as i64,
                Some(Number::Float { value, .. }) => value as i64,
                None => return fault(self.place, "a condition has a wrong number"),
            },
            Kind::Name(name) => i64::from(&**name == "true"),
            Kind::Mark("!") => i64::from(self.unary(depth + 1)? == 0),
            Kind::Mark("-") => self.unary(depth + 1)?.wrapping_neg(),
            Kind::Mark("+") => self.unary(depth + 1)?,
            Kind::Mark("~") => !self.unary(depth + 1)?,
            Kind::Mark("(") => {
                let value = self.binary(0, depth + 1)?;
                if self.mark() != Some(")") {
                    return fault(self.place, "a condition has an open bracket");
                }
                self.at += 1;
                value
            }
            _ => return fault(self.place, "a condition has no value"),
        })
    }
}
